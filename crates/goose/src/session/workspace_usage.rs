use super::session_manager::{SessionManager, SessionType};
use anyhow::Result;
use oi_kit_providers::conversation::token_usage::Usage;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
pub(crate) enum WorkspaceUsagePosition {
    Request(i64),
    CarriedForward(String),
}

pub(crate) struct WorkspaceUsageQuery<'a> {
    pub cwd: &'a str,
    pub root_types: &'a [SessionType],
    pub since: Option<i64>,
    pub until: Option<i64>,
    pub after: Option<&'a WorkspaceUsagePosition>,
    pub limit: u32,
}

#[derive(sqlx::FromRow)]
pub(crate) struct WorkspaceUsageRow {
    pub id: Option<i64>,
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
    pub(crate) fn position(&self) -> WorkspaceUsagePosition {
        match self.id {
            Some(id) => WorkspaceUsagePosition::Request(id),
            None => WorkspaceUsagePosition::CarriedForward(self.root_session_id.clone()),
        }
    }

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
        let (after_root, after_id) = match query.after {
            Some(WorkspaceUsagePosition::Request(id)) => (None, *id),
            Some(WorkspaceUsagePosition::CarriedForward(root)) => (Some(root.as_str()), 0),
            None => (None, 0),
        };
        // Page dated requests first. A root's carried usage keeps its position
        // across reconciliation because both its ledger rows and remainder contribute.
        let rows = sqlx::query_as(
            r#"
            WITH RECURSIVE tree(root_session_id, session_id) AS (
                SELECT id, id FROM sessions
                WHERE parent_session_id IS NULL
                  AND (?1 IS NULL OR id > ?1)
                  AND working_dir = ?2
                  AND session_type IN (SELECT value FROM json_each(?3))
                UNION ALL
                SELECT tree.root_session_id, s.id FROM tree
                JOIN sessions s INDEXED BY idx_sessions_parent ON s.parent_session_id = tree.session_id
                WHERE s.session_type = 'sub_agent'
            ),
            dated AS (
                SELECT tree.root_session_id, u.id, u.session_id, u.created_timestamp, u.model,
                       u.input_tokens, u.output_tokens, u.total_tokens, u.cache_read_tokens,
                       u.cache_write_tokens, u.cost, u.cost_source, u.is_compaction
                FROM tree
                JOIN usage_ledger u ON u.session_id = tree.session_id
                WHERE ?1 IS NULL
                  AND u.id > ?4
                  AND u.created_timestamp >= ?5 AND u.created_timestamp < ?6
                  AND u.cost_source IS NOT 'carried_forward'
                ORDER BY u.id
                LIMIT ?7
            ),
            session_carried AS (
                SELECT tree.root_session_id,
                       MAX(COALESCE(s.accumulated_input_tokens, 0), COALESCE(SUM(u.input_tokens), 0))
                           - COALESCE(SUM(u.input_tokens) FILTER (WHERE u.cost_source IS NOT 'carried_forward'), 0) AS input_tokens,
                       MAX(COALESCE(s.accumulated_output_tokens, 0), COALESCE(SUM(u.output_tokens), 0))
                           - COALESCE(SUM(u.output_tokens) FILTER (WHERE u.cost_source IS NOT 'carried_forward'), 0) AS output_tokens,
                       MAX(COALESCE(s.accumulated_total_tokens, 0), COALESCE(SUM(u.total_tokens), 0))
                           - COALESCE(SUM(u.total_tokens) FILTER (WHERE u.cost_source IS NOT 'carried_forward'), 0) AS total_tokens,
                       MAX(COALESCE(s.accumulated_cache_read_tokens, 0), COALESCE(SUM(u.cache_read_tokens), 0))
                           - COALESCE(SUM(u.cache_read_tokens) FILTER (WHERE u.cost_source IS NOT 'carried_forward'), 0) AS cache_read_tokens,
                       MAX(COALESCE(s.accumulated_cache_write_tokens, 0), COALESCE(SUM(u.cache_write_tokens), 0))
                           - COALESCE(SUM(u.cache_write_tokens) FILTER (WHERE u.cost_source IS NOT 'carried_forward'), 0) AS cache_write_tokens,
                       CASE
                           WHEN SUM(u.cost) IS NULL THEN MAX(s.accumulated_cost, 0.0)
                           WHEN s.accumulated_cost > SUM(u.cost) + 1e-9 THEN s.accumulated_cost - SUM(u.cost)
                               + COALESCE(SUM(u.cost) FILTER (WHERE u.cost_source = 'carried_forward'), 0.0)
                           ELSE SUM(u.cost) FILTER (WHERE u.cost_source = 'carried_forward')
                       END AS cost
                FROM tree
                JOIN sessions s ON s.id = tree.session_id
                LEFT JOIN usage_ledger u ON u.session_id = s.id
                GROUP BY tree.root_session_id, s.id
            ),
            carried AS (
                SELECT root_session_id, NULL AS id, root_session_id AS session_id,
                       0 AS created_timestamp, NULL AS model, SUM(input_tokens) AS input_tokens,
                       SUM(output_tokens) AS output_tokens, SUM(total_tokens) AS total_tokens,
                       SUM(cache_read_tokens) AS cache_read_tokens, SUM(cache_write_tokens) AS cache_write_tokens,
                       SUM(cost) AS cost, NULL AS cost_source, 0 AS is_compaction
                FROM session_carried
                WHERE input_tokens > 0 OR output_tokens > 0 OR total_tokens > 0
                   OR cache_read_tokens > 0 OR cache_write_tokens > 0 OR cost IS NOT NULL
                GROUP BY root_session_id
                ORDER BY root_session_id
                LIMIT (SELECT ?7 - COUNT(*) FROM dated)
            ),
            page AS (
                SELECT * FROM dated
                UNION ALL
                SELECT * FROM carried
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
            ORDER BY page.id IS NULL, page.id, page.root_session_id
            "#,
        )
        .bind(after_root)
        .bind(query.cwd)
        .bind(serde_json::to_string(query.root_types)?)
        .bind(after_id)
        .bind(query.since.unwrap_or(i64::MIN))
        .bind(query.until.unwrap_or(i64::MAX))
        .bind(i64::from(query.limit))
        .fetch_all(self.storage().pool().await?)
        .await?;
        Ok(rows)
    }
}
