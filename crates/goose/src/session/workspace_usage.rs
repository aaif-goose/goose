use super::session_manager::{SessionManager, SessionType};
use anyhow::Result;
use oi_kit_providers::conversation::token_usage::Usage;

pub(crate) struct WorkspaceUsageQuery<'a> {
    pub cwd: &'a str,
    pub root_types: &'a [SessionType],
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub after_id: i64,
    pub limit: u32,
}

#[derive(sqlx::FromRow)]
pub(crate) struct WorkspaceUsageRow {
    pub id: i64,
    pub root_session_id: String,
    pub session_id: String,
    pub tags_json: String,
    pub created_timestamp: i64,
    pub model: Option<String>,
    input_tokens: Option<i64>,
    output_tokens: Option<i64>,
    total_tokens: Option<i64>,
    cache_read_tokens: Option<i64>,
    cache_write_tokens: Option<i64>,
    pub cost: Option<f64>,
    pub cost_source: Option<String>,
    pub is_compaction: bool,
}

impl WorkspaceUsageRow {
    pub(crate) fn tokens(&self) -> Usage {
        Usage::new(self.input_tokens, self.output_tokens, self.total_tokens)
            .with_cache_tokens(self.cache_read_tokens, self.cache_write_tokens)
    }
}

impl SessionManager {
    pub(crate) async fn list_workspace_usage(
        &self,
        query: WorkspaceUsageQuery<'_>,
    ) -> Result<Vec<WorkspaceUsageRow>> {
        // Page the ledger before joining tags so neither multiple tags nor large
        // session trees inflate the number of records read into memory.
        let rows = sqlx::query_as(
            r#"
            WITH RECURSIVE tree(root_session_id, session_id) AS (
                SELECT id, id FROM sessions
                WHERE parent_session_id IS NULL
                  AND working_dir = ?
                  AND session_type IN (SELECT value FROM json_each(?))
                UNION ALL
                SELECT tree.root_session_id, s.id FROM tree
                JOIN sessions s ON s.parent_session_id = tree.session_id
                WHERE s.session_type = 'sub_agent'
            ),
            page AS (
                SELECT tree.root_session_id, u.*
                FROM tree
                JOIN usage_ledger u ON u.session_id = tree.session_id
                WHERE u.id > ?
                  AND (u.cost_source = 'carried_forward'
                       OR (u.created_timestamp >= ? AND u.created_timestamp < ?))
                ORDER BY u.id
                LIMIT ?
            ),
            page_tags AS (
                SELECT session_id, json_group_object(key, value) AS tags_json
                FROM session_tags
                WHERE session_id IN (SELECT root_session_id FROM page)
                GROUP BY session_id
            )
            SELECT page.id, page.root_session_id, page.session_id, page.created_timestamp,
                   page.model, page.input_tokens, page.output_tokens, page.total_tokens,
                   page.cache_read_tokens, page.cache_write_tokens, page.cost, page.cost_source,
                   COALESCE(page_tags.tags_json, '{}') AS tags_json,
                   COALESCE(page.is_compaction, 0) AS is_compaction
            FROM page
            LEFT JOIN page_tags ON page_tags.session_id = page.root_session_id
            ORDER BY page.id
            "#,
        )
        .bind(query.cwd)
        .bind(serde_json::to_string(query.root_types)?)
        .bind(query.after_id)
        .bind(query.since.unwrap_or(i64::MIN))
        .bind(query.until.unwrap_or(i64::MAX))
        .bind(i64::from(query.limit))
        .fetch_all(self.storage().pool().await?)
        .await?;
        Ok(rows)
    }
}
