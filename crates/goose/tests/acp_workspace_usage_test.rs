#[allow(dead_code)]
#[path = "acp_common_tests/mod.rs"]
mod common_tests;

use anyhow::{Context, Result};
use common_tests::fixtures::server::AcpServerConnection;
use common_tests::fixtures::{run_test, send_custom, Connection, TestConnectionConfig};
use goose::config::GooseMode;
use goose::conversation::message::{Message, MessageUsage};
use goose::session::session_manager::{DB_NAME, SESSIONS_FOLDER};
use goose::session::{SessionManager, SessionType};
use goose_acp_types::custom_notifications::CostSourceData;
use goose_acp_types::custom_requests::ListWorkspaceUsageResponse;
use goose_test_support::EnforceSessionId;
use oi_kit_providers::conversation::token_usage::Usage;
use serde_json::{json, Value};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::path::Path;
use std::sync::Arc;

const LIST_WORKSPACE_USAGE: &str = "_goose/unstable/session/usage/list";

async fn create_session(manager: &SessionManager, cwd: &Path, kind: SessionType) -> Result<String> {
    Ok(manager
        .create_session(
            cwd.to_path_buf(),
            kind.to_string(),
            kind,
            GooseMode::default(),
        )
        .await?
        .id)
}

async fn usage_page(
    connection: &AcpServerConnection,
    request: Value,
) -> Result<ListWorkspaceUsageResponse> {
    let response = send_custom(connection.cx(), LIST_WORKSPACE_USAGE, request).await?;
    assert!(!response.to_string().contains("private transcript marker"));
    Ok(serde_json::from_value(response)?)
}

#[test]
fn workspace_usage_is_scoped_and_paginated() {
    run_test(async {
        workspace_usage_fixture().await.unwrap();
    });
}

async fn workspace_usage_fixture() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let data_root = directory.path();
    let workspace = data_root.join("workspace");
    let other_workspace = data_root.join("workspace-other");
    let manager = SessionManager::new(data_root.to_path_buf());

    let root = create_session(&manager, &workspace, SessionType::Acp).await?;
    let child = create_session(&manager, &other_workspace, SessionType::SubAgent).await?;
    let grandchild = create_session(&manager, &other_workspace, SessionType::SubAgent).await?;
    let untagged = create_session(&manager, &workspace, SessionType::User).await?;
    let outside = create_session(&manager, &other_workspace, SessionType::Acp).await?;
    let hidden = create_session(&manager, &workspace, SessionType::Hidden).await?;
    let unrelated_child = create_session(&manager, &workspace, SessionType::SubAgent).await?;
    for (session, parent) in [
        (&child, &root),
        (&grandchild, &child),
        (&unrelated_child, &outside),
    ] {
        manager
            .update(session)
            .parent_session_id(Some(parent.clone()))
            .apply()
            .await?;
    }
    manager
        .set_session_tags(
            &root,
            &[
                ("buzz.agent".into(), "example-agent".into()),
                ("buzz.thread".into(), "example-thread".into()),
            ],
        )
        .await?;
    manager
        .add_message(
            &root,
            &Message::user().with_text("private transcript marker"),
        )
        .await?;

    let db = SqlitePoolOptions::new()
        .connect_with(
            SqliteConnectOptions::new().filename(data_root.join(SESSIONS_FOLDER).join(DB_NAME)),
        )
        .await?;
    for (session, timestamp, model, cost_source, compaction, cost) in [
        (
            &root,
            100,
            Some("before-range"),
            Some("estimated"),
            false,
            0.25,
        ),
        (&root, 110, None, Some("carried_forward"), false, 1.0),
        (&child, 90, None, Some("carried_forward"), false, 0.5),
        (
            &root,
            101,
            Some("root-model"),
            Some("provider_reported"),
            false,
            0.25,
        ),
        (
            &child,
            101,
            Some("child-model"),
            Some("estimated"),
            false,
            0.125,
        ),
        (&outside, 101, Some("other-workspace"), None, false, 2.0),
        (&hidden, 101, Some("hidden"), None, false, 2.0),
        (
            &unrelated_child,
            101,
            Some("child-of-other-workspace"),
            None,
            false,
            2.0,
        ),
        (
            &grandchild,
            102,
            Some("compaction-model"),
            Some("estimated"),
            true,
            0.125,
        ),
        (&untagged, 102, Some("untagged-model"), None, false, 0.5),
        (&root, 103, Some("after-range"), None, false, 0.25),
    ] {
        sqlx::query(
            "INSERT INTO usage_ledger (
                session_id, created_timestamp, model, cost_source, is_compaction, cost,
                input_tokens, output_tokens, total_tokens, cache_read_tokens, cache_write_tokens
             ) VALUES (?, ?, ?, ?, ?, ?, 20, 5, 25, 4, 3)",
        )
        .bind(session)
        .bind(timestamp)
        .bind(model)
        .bind(cost_source)
        .bind(compaction)
        .bind(cost)
        .execute(&db)
        .await?;
    }
    db.close().await;

    let openai =
        common_tests::fixtures::OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default()))
            .await;
    let connection = AcpServerConnection::new(
        TestConnectionConfig {
            data_root: data_root.to_path_buf(),
            ..Default::default()
        },
        openai,
    )
    .await;
    let mut request = json!({
        "cwd": workspace,
        "since": "1970-01-01T00:01:40.500Z",
        "until": "1970-01-01T00:01:43Z",
        "limit": 2,
    });

    let first = usage_page(&connection, request.clone()).await?;
    assert_eq!(first.sessions.len(), 1);
    let dated = &first.sessions[0];
    assert_eq!(dated.root_session_id, root);
    assert_eq!(dated.tags.len(), 2);
    assert_eq!(dated.tags["buzz.agent"], "example-agent");
    assert!(dated.carried_forward.is_none());
    request["cursor"] = json!(first.next_cursor.context("missing second page cursor")?);

    for (field, value) in [
        ("cwd", json!(other_workspace)),
        ("since", json!("1970-01-01T00:01:42Z")),
    ] {
        let mut changed = request.clone();
        changed[field] = value;
        let error = send_custom(connection.cx(), LIST_WORKSPACE_USAGE, changed)
            .await
            .expect_err("cursor should be bound to the workspace and dates");
        assert!(error.to_string().contains("does not match filters"));
    }

    assert_eq!(dated.requests.len(), 2);
    let parent_request = &dated.requests[0];
    assert_eq!(parent_request.session_id, root);
    assert_eq!(parent_request.model.as_deref(), Some("root-model"));
    assert_eq!(parent_request.timestamp, "1970-01-01T00:01:41+00:00");
    assert_eq!(parent_request.usage.input_tokens, Some(20));
    assert_eq!(parent_request.usage.output_tokens, Some(5));
    assert_eq!(parent_request.usage.cache_read_tokens, Some(4));
    assert_eq!(parent_request.usage.cache_write_tokens, Some(3));
    assert_eq!(parent_request.usage.cost, Some(0.25));
    assert_eq!(
        parent_request.cost_source,
        Some(CostSourceData::ProviderReported)
    );
    assert_eq!(dated.requests[1].session_id, child);

    let second = usage_page(&connection, request.clone()).await?;
    assert_eq!(second.sessions.len(), 2);
    assert_eq!(second.sessions[0].root_session_id, root);
    assert_eq!(second.sessions[0].requests.len(), 1);
    let compaction = &second.sessions[0].requests[0];
    assert_eq!(compaction.session_id, grandchild);
    assert!(compaction.is_compaction);
    assert_eq!(compaction.cost_source, Some(CostSourceData::Estimated));
    assert_eq!(second.sessions[1].root_session_id, untagged);
    assert_eq!(second.sessions[1].requests.len(), 1);
    assert!(second.sessions[1].tags.is_empty());

    request["cursor"] = json!(second.next_cursor.context("missing third page cursor")?);
    let last = usage_page(&connection, request).await?;
    assert!(last.next_cursor.is_none());
    assert_eq!(last.sessions.len(), 1);
    let carried = &last.sessions[0];
    assert_eq!(carried.root_session_id, root);
    assert_eq!(carried.tags["buzz.agent"], "example-agent");
    assert!(carried.requests.is_empty());
    let totals = carried
        .carried_forward
        .as_ref()
        .context("missing carried usage")?;
    assert_eq!(totals.cost, Some(1.5));
    assert_eq!(totals.total_tokens, Some(50));

    for invalid in [
        json!({ "cwd": "relative/path" }),
        json!({ "cwd": workspace, "since": "yesterday" }),
        json!({ "cwd": workspace, "limit": 1001 }),
    ] {
        assert!(send_custom(connection.cx(), LIST_WORKSPACE_USAGE, invalid)
            .await
            .is_err());
    }
    Ok(())
}

#[test]
fn workspace_usage_includes_imported_and_unreconciled_usage() {
    run_test(async {
        imported_workspace_usage_fixture().await.unwrap();
    });
}

async fn imported_workspace_usage_fixture() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let data_root = directory.path();
    let workspace = data_root.join("workspace");
    let manager = SessionManager::new(data_root.to_path_buf());
    let source = SessionManager::new(data_root.join("source"));
    let source_id = create_session(&source, &workspace, SessionType::Acp).await?;
    source
        .update(&source_id)
        .accumulated_usage(Usage::new(Some(80), Some(20), Some(100)))
        .accumulated_cost(Some(1.0))
        .apply()
        .await?;
    let root = manager
        .import_session(&source.export_session(&source_id).await?, None)
        .await?
        .id;

    let child = create_session(&manager, data_root, SessionType::SubAgent).await?;
    let request_usage = Usage::new(Some(8), Some(2), Some(10)).with_cache_tokens(Some(1), Some(1));
    let ledger = MessageUsage {
        input_tokens: Some(8),
        output_tokens: Some(2),
        total_tokens: Some(10),
        cache_read_tokens: Some(1),
        cache_write_tokens: Some(1),
        cost: Some(0.25),
        ..Default::default()
    };
    manager
        .record_usage_metrics(&child, None, request_usage, "test-model", &ledger)
        .await?;
    manager
        .update(&child)
        .parent_session_id(Some(root.clone()))
        .accumulated_usage(
            Usage::new(Some(8), Some(2), Some(10)).with_cache_tokens(Some(4), Some(3)),
        )
        .accumulated_cost(Some(0.75))
        .apply()
        .await?;
    let second_root = manager
        .create_session_with_id(
            "zz-legacy",
            workspace.clone(),
            "Legacy session".into(),
            SessionType::Acp,
            GooseMode::default(),
        )
        .await?;
    manager
        .update(&second_root.id)
        .accumulated_cost(Some(0.0))
        .apply()
        .await?;

    let openai =
        common_tests::fixtures::OpenAiFixture::new(vec![], Arc::new(EnforceSessionId::default()))
            .await;
    let connection = AcpServerConnection::new(
        TestConnectionConfig {
            data_root: data_root.to_path_buf(),
            ..Default::default()
        },
        openai,
    )
    .await;
    let request = json!({ "cwd": workspace, "until": "1970-01-01T00:01:00Z", "limit": 1 });
    let page = usage_page(&connection, request.clone()).await?;
    assert_eq!(page.sessions.len(), 1);
    let session = &page.sessions[0];
    assert_eq!(session.root_session_id, root);
    assert!(session.requests.is_empty());
    let carried = session
        .carried_forward
        .as_ref()
        .context("missing carried usage")?;
    assert_eq!(carried.input_tokens, Some(80));
    assert_eq!(carried.output_tokens, Some(20));
    assert_eq!(carried.total_tokens, Some(100));
    assert_eq!(carried.cache_read_tokens, Some(3));
    assert_eq!(carried.cache_write_tokens, Some(2));
    assert_eq!(carried.cost, Some(1.5));

    let unbounded = usage_page(&connection, json!({ "cwd": workspace })).await?;
    let full_root = &unbounded.sessions[0];
    assert_eq!(full_root.root_session_id, root);
    assert_eq!(full_root.requests.len(), 1);
    assert_eq!(full_root.requests[0].session_id, child);
    let expected = manager.get_session_usage_totals(&root).await?;
    assert_eq!(
        Some(carried.total_tokens.unwrap() + full_root.requests[0].usage.total_tokens.unwrap()),
        expected.accumulated_usage.total_tokens
    );
    assert_eq!(
        Some(carried.cost.unwrap() + full_root.requests[0].usage.cost.unwrap()),
        expected.accumulated_cost
    );

    for id in [&root, &child] {
        manager
            .record_usage_metrics(id, None, request_usage, "test-model", &ledger)
            .await?;
    }
    let mut next_request = request.clone();
    next_request["cursor"] = json!(page
        .next_cursor
        .as_deref()
        .context("missing carried cursor")?);
    let next = usage_page(&connection, next_request).await?;
    assert!(next.next_cursor.is_none());
    assert_eq!(next.sessions.len(), 1);
    assert_eq!(next.sessions[0].root_session_id, second_root.id);
    let zero = next.sessions[0]
        .carried_forward
        .as_ref()
        .context("missing zero cost")?;
    assert_eq!(zero.cost, Some(0.0));
    let refreshed = usage_page(&connection, request).await?;
    assert_eq!(
        serde_json::to_value(refreshed)?,
        serde_json::to_value(page)?
    );
    Ok(())
}
