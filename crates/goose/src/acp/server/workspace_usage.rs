use super::{AcpConnection, ResultExt, ACP_VISIBLE_SESSION_TYPES};
use crate::session::session_manager::SessionUsageTotals;
use crate::session::workspace_usage::{WorkspaceUsageQuery, WorkspaceUsageRow};
use agent_client_protocol::Error;
use anyhow::{Context, Result};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use chrono::{DateTime, Utc};
use goose_acp_types::custom_notifications::CostSourceData;
use goose_acp_types::custom_requests::{
    ListWorkspaceUsageRequest, ListWorkspaceUsageResponse, WorkspaceUsageAmounts,
    WorkspaceUsageEntry, WorkspaceUsageSession,
};
use indexmap::map::Entry;
use indexmap::IndexMap;
use oi_kit_providers::conversation::token_usage::Usage;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

const DEFAULT_PAGE_SIZE: u32 = 200;
const MAX_PAGE_SIZE: u32 = 1000;

#[derive(PartialEq, Serialize, Deserialize)]
struct WorkspaceUsageFilters {
    cwd: String,
    since: Option<i64>,
    until: Option<i64>,
}

#[derive(Serialize, Deserialize)]
struct WorkspaceUsageCursor {
    filters: WorkspaceUsageFilters,
    after_id: i64,
}

impl WorkspaceUsageFilters {
    fn after_id(&self, cursor: Option<&str>) -> Result<i64, Error> {
        let Some(cursor) = cursor else {
            return Ok(0);
        };
        let bad_cursor = || Error::invalid_params().data("malformed workspace usage cursor");
        let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| bad_cursor())?;
        let cursor: WorkspaceUsageCursor =
            serde_json::from_slice(&bytes).map_err(|_| bad_cursor())?;
        if cursor.after_id <= 0 {
            return Err(bad_cursor());
        }
        if cursor.filters != *self {
            return Err(
                Error::invalid_params().data("workspace usage cursor does not match filters")
            );
        }
        Ok(cursor.after_id)
    }
}

fn parse_bound(value: Option<&str>, field: &str) -> Result<Option<DateTime<Utc>>, Error> {
    value
        .map(|value| {
            DateTime::parse_from_rfc3339(value)
                .map(|value| value.to_utc())
                .map_err(|_| Error::invalid_params().data(format!("{field} must be RFC 3339")))
        })
        .transpose()
}

fn ledger_bound(bound: DateTime<Utc>) -> i64 {
    // The ledger stores whole seconds. Rounding up preserves both >= and < bounds.
    bound.timestamp() + i64::from(bound.timestamp_subsec_nanos() > 0)
}

fn usage_amounts(tokens: Usage, cost: Option<f64>) -> WorkspaceUsageAmounts {
    WorkspaceUsageAmounts {
        input_tokens: tokens.input_tokens,
        output_tokens: tokens.output_tokens,
        total_tokens: tokens.total_tokens,
        cache_read_tokens: tokens.cache_read_input_tokens,
        cache_write_tokens: tokens.cache_write_input_tokens,
        cost,
    }
}

#[derive(Default)]
struct SessionPage {
    tags: BTreeMap<String, String>,
    requests: Vec<WorkspaceUsageEntry>,
    carried_forward: Option<SessionUsageTotals>,
}

fn group_rows(rows: Vec<WorkspaceUsageRow>) -> Result<Vec<WorkspaceUsageSession>> {
    let mut sessions = IndexMap::new();
    for row in rows {
        let tokens = row.tokens();
        let session = match sessions.entry(row.root_session_id) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(SessionPage {
                tags: serde_json::from_str(&row.tags_json)?,
                ..Default::default()
            }),
        };
        if row.cost_source.as_deref() == Some("carried_forward") {
            let totals = session.carried_forward.get_or_insert_with(Default::default);
            totals.accumulated_usage += tokens;
            if let Some(cost) = row.cost {
                *totals.accumulated_cost.get_or_insert(0.0) += cost;
            }
            continue;
        }
        session.requests.push(WorkspaceUsageEntry {
            session_id: row.session_id,
            timestamp: DateTime::from_timestamp(row.created_timestamp, 0)
                .context("invalid timestamp in usage ledger")?
                .to_rfc3339(),
            model: row.model,
            usage: usage_amounts(tokens, row.cost),
            cost_source: match row.cost_source.as_deref() {
                Some("provider_reported") => Some(CostSourceData::ProviderReported),
                Some("estimated") => Some(CostSourceData::Estimated),
                _ => None,
            },
            is_compaction: row.is_compaction,
        });
    }

    Ok(sessions
        .into_iter()
        .map(|(root_session_id, session)| WorkspaceUsageSession {
            root_session_id,
            tags: session.tags,
            requests: session.requests,
            carried_forward: session
                .carried_forward
                .map(|totals| usage_amounts(totals.accumulated_usage, totals.accumulated_cost)),
        })
        .collect())
}

impl AcpConnection {
    pub(super) async fn on_list_workspace_usage(
        &self,
        req: ListWorkspaceUsageRequest,
    ) -> Result<ListWorkspaceUsageResponse, Error> {
        let cwd = Path::new(&req.cwd);
        if !cwd.is_absolute() {
            return Err(Error::invalid_params().data("cwd must be an absolute path"));
        }
        if self
            .session_cwd
            .as_ref()
            .is_some_and(|host_cwd| host_cwd.as_os_str() != cwd.as_os_str())
        {
            return Err(Error::invalid_params().data("cwd must match the connection workspace"));
        }
        let since = parse_bound(req.since.as_deref(), "since")?;
        let until = parse_bound(req.until.as_deref(), "until")?;
        if matches!((since, until), (Some(since), Some(until)) if since >= until) {
            return Err(Error::invalid_params().data("since must be earlier than until"));
        }

        let limit = req.limit.unwrap_or(DEFAULT_PAGE_SIZE);
        if !(1..=MAX_PAGE_SIZE).contains(&limit) {
            return Err(Error::invalid_params()
                .data(format!("limit must be between 1 and {MAX_PAGE_SIZE}")));
        }
        let filters = WorkspaceUsageFilters {
            cwd: req.cwd,
            since: since.map(ledger_bound),
            until: until.map(ledger_bound),
        };
        let after_id = filters.after_id(req.cursor.as_deref())?;
        let mut rows = self
            .services
            .session_manager
            .list_workspace_usage(WorkspaceUsageQuery {
                cwd: &filters.cwd,
                root_types: &ACP_VISIBLE_SESSION_TYPES,
                since: filters.since,
                until: filters.until,
                after_id,
                limit: limit + 1,
            })
            .await
            .internal_err()?;
        let next_cursor = if rows.len() > limit as usize {
            rows.truncate(limit as usize);
            let token = WorkspaceUsageCursor {
                filters,
                after_id: rows[limit as usize - 1].id,
            };
            Some(URL_SAFE_NO_PAD.encode(serde_json::to_vec(&token).internal_err()?))
        } else {
            None
        };
        Ok(ListWorkspaceUsageResponse {
            sessions: group_rows(rows).internal_err()?,
            next_cursor,
        })
    }
}
