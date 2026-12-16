use super::{AcpConnection, ResultExt, ACP_VISIBLE_SESSION_TYPES};
use crate::acp::custom_requests::{
    SessionCostAggregateGroup, SessionCostAggregateGroupBy, SessionCostAggregateRequest,
    SessionCostAggregateResponse,
};

impl AcpConnection {
    pub(super) async fn on_aggregate_session_costs(
        &self,
        req: SessionCostAggregateRequest,
    ) -> Result<SessionCostAggregateResponse, agent_client_protocol::Error> {
        let aggregates = match req.group_by {
            SessionCostAggregateGroupBy::WorkingDirectory => self
                .services
                .session_manager
                .aggregate_session_costs(&ACP_VISIBLE_SESSION_TYPES)
                .await
                .internal_err()?,
        };

        let groups = aggregates
            .into_iter()
            .map(|aggregate| SessionCostAggregateGroup {
                group_key: aggregate.working_dir,
                total_cost: aggregate.total_cost,
                session_count: aggregate.session_count,
                sessions_with_cost: aggregate.sessions_with_cost,
            })
            .collect();

        Ok(SessionCostAggregateResponse { groups })
    }
}
