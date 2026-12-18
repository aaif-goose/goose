use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::{anyhow, Result};
use tokio::sync::{Mutex, Notify, OwnedMutexGuard};
use tokio_util::sync::CancellationToken;

use crate::agents::state_machine::SystemPromptSnapshot;
use crate::agents::tool_snapshot::ToolSnapshot;
use crate::permission::Permission;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ConfirmationAnswer {
    LiveHandled,
    StateMachine(Permission),
}

pub(super) struct SessionToolConfirmationState {
    // Held for the lifetime of one Agent::reply stream, including confirmation waits and resumes.
    turn_lock: Arc<Mutex<()>>,
    // Serializes submit_tool_confirmation so concurrent answers cannot both be accepted.
    pub(super) confirmation_submission_lock: Mutex<()>,
    // Tracks requests from the current confirmation pause; None means still unanswered.
    confirmations: StdMutex<HashMap<String, Option<ConfirmationAnswer>>>,
    tool_snapshot: Arc<StdMutex<Option<Arc<ToolSnapshot>>>>,
    system_prompt_snapshot: Arc<StdMutex<Option<SystemPromptSnapshot>>>,
    // Wakes wait_for_all_confirmation_answers; confirmations remains the source of truth.
    confirmation_answered: Notify,
}

impl SessionToolConfirmationState {
    fn new() -> Self {
        Self {
            turn_lock: Arc::new(Mutex::new(())),
            confirmation_submission_lock: Mutex::new(()),
            confirmations: StdMutex::new(HashMap::new()),
            tool_snapshot: Arc::new(StdMutex::new(None)),
            system_prompt_snapshot: Arc::new(StdMutex::new(None)),
            confirmation_answered: Notify::new(),
        }
    }

    pub(super) fn try_start_turn(self: &Arc<Self>) -> Result<ActiveTurnGuard> {
        let turn_lock_guard = self
            .turn_lock
            .clone()
            .try_lock_owned()
            .map_err(|_| anyhow!("session already has an active turn"))?;
        Ok(ActiveTurnGuard {
            state: self.clone(),
            _turn_lock_guard: turn_lock_guard,
        })
    }

    pub(super) fn register_request(&self, request_id: String) {
        self.confirmations
            .lock()
            .expect("tool confirmation state unavailable")
            .entry(request_id)
            .or_insert(None);
    }

    pub(super) fn answer(&self, request_id: &str) -> Option<ConfirmationAnswer> {
        self.confirmations
            .lock()
            .expect("tool confirmation state unavailable")
            .get(request_id)
            .and_then(Clone::clone)
    }

    pub(super) fn contains_request(&self, request_id: &str) -> bool {
        self.confirmations
            .lock()
            .expect("tool confirmation state unavailable")
            .contains_key(request_id)
    }

    pub(super) fn record_answer(&self, request_id: &str, answer: ConfirmationAnswer) -> Result<()> {
        let declined = matches!(
            answer,
            ConfirmationAnswer::StateMachine(
                Permission::DenyOnce | Permission::AlwaysDeny | Permission::Cancel
            )
        );
        let mut confirmations = self
            .confirmations
            .lock()
            .expect("tool confirmation state unavailable");
        match confirmations.get_mut(request_id) {
            None => return Err(anyhow!("tool confirmation request is no longer active")),
            Some(Some(_)) => return Err(anyhow!("tool confirmation request was already answered")),
            Some(slot @ None) => *slot = Some(answer),
        }
        if declined {
            if let Some(tools) = self.current_tool_snapshot() {
                tools.discard_write_approval(request_id);
            }
        }
        drop(confirmations);
        self.confirmation_answered.notify_waiters();
        Ok(())
    }

    pub(super) async fn wait_for_all_confirmation_answers(
        &self,
        cancel: &CancellationToken,
    ) -> bool {
        loop {
            let answer_received = self.confirmation_answered.notified();
            tokio::pin!(answer_received);
            answer_received.as_mut().enable();

            let completed = {
                let confirmations = self
                    .confirmations
                    .lock()
                    .expect("tool confirmation state unavailable");
                (!confirmations.is_empty() && confirmations.values().all(Option::is_some)).then(
                    || {
                        confirmations.values().any(|answer| {
                            matches!(answer, Some(ConfirmationAnswer::StateMachine(_)))
                        })
                    },
                )
            };
            if let Some(has_state_machine_answer) = completed {
                return has_state_machine_answer;
            }

            tokio::select! {
                _ = answer_received => {}
                _ = cancel.cancelled() => {
                    self.clear_write_approvals();
                    return true;
                }
            }
        }
    }

    pub(super) fn clear_confirmations(&self) {
        self.confirmations
            .lock()
            .expect("tool confirmation state unavailable")
            .clear();
        self.clear_write_approvals();
    }

    fn current_tool_snapshot(&self) -> Option<Arc<ToolSnapshot>> {
        self.tool_snapshot
            .lock()
            .expect("tool snapshot unavailable")
            .clone()
    }

    pub(super) fn clear_write_approvals(&self) {
        if let Some(tools) = self.current_tool_snapshot() {
            tools.clear_write_approvals();
        }
    }

    pub(super) fn tool_snapshot(&self) -> Arc<StdMutex<Option<Arc<ToolSnapshot>>>> {
        Arc::clone(&self.tool_snapshot)
    }

    pub(super) fn system_prompt_snapshot(&self) -> Arc<StdMutex<Option<SystemPromptSnapshot>>> {
        Arc::clone(&self.system_prompt_snapshot)
    }

    pub(super) fn start_new_turn(&self) {
        self.clear_confirmations();
        self.clear_tool_snapshot();
        self.clear_system_prompt_snapshot();
    }

    fn has_confirmations(&self) -> bool {
        !self
            .confirmations
            .lock()
            .expect("tool confirmation state unavailable")
            .is_empty()
    }

    pub(super) fn clear_tool_snapshot(&self) {
        *self
            .tool_snapshot
            .lock()
            .expect("tool snapshot unavailable") = None;
    }

    pub(super) fn clear_system_prompt_snapshot(&self) {
        *self
            .system_prompt_snapshot
            .lock()
            .expect("system prompt snapshot unavailable") = None;
    }
}

pub(super) struct ActiveTurnGuard {
    state: Arc<SessionToolConfirmationState>,
    _turn_lock_guard: OwnedMutexGuard<()>,
}

impl ActiveTurnGuard {
    pub(super) fn state(&self) -> &Arc<SessionToolConfirmationState> {
        &self.state
    }
}

impl Drop for ActiveTurnGuard {
    fn drop(&mut self) {
        if !self.state.has_confirmations() {
            self.state.clear_tool_snapshot();
            self.state.clear_system_prompt_snapshot();
        }
    }
}

pub(super) struct ToolConfirmationCoordinator {
    sessions: StdMutex<HashMap<String, Arc<SessionToolConfirmationState>>>,
}

impl ToolConfirmationCoordinator {
    pub(super) fn new() -> Self {
        Self {
            sessions: StdMutex::new(HashMap::new()),
        }
    }

    pub(super) fn session(&self, session_id: &str) -> Arc<SessionToolConfirmationState> {
        self.sessions
            .lock()
            .expect("tool confirmation coordinator unavailable")
            .entry(session_id.to_string())
            .or_insert_with(|| Arc::new(SessionToolConfirmationState::new()))
            .clone()
    }

    pub(super) fn has_active_turn(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .expect("tool confirmation coordinator unavailable")
            .get(session_id)
            .is_some_and(|state| state.turn_lock.try_lock().is_err())
    }

    #[cfg(test)]
    pub(super) fn tracks(&self, session_id: &str) -> bool {
        self.sessions
            .lock()
            .expect("tool confirmation coordinator unavailable")
            .contains_key(session_id)
    }

    pub(super) fn release(&self, session_id: &str) {
        self.sessions
            .lock()
            .expect("tool confirmation coordinator unavailable")
            .remove(session_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_a_second_active_turn_and_releases_on_drop() {
        let coordinator = ToolConfirmationCoordinator::new();
        let session = coordinator.session("session");
        let guard = session.try_start_turn().unwrap();

        assert!(session.try_start_turn().is_err());

        drop(guard);
        assert!(session.try_start_turn().is_ok());
    }

    #[tokio::test]
    async fn waits_for_every_confirmation_in_the_batch() {
        let coordinator = ToolConfirmationCoordinator::new();
        let session = coordinator.session("session");
        let _guard = session.try_start_turn().unwrap();
        session.register_request("request-1".to_string());
        session.register_request("request-2".to_string());
        session
            .record_answer(
                "request-1",
                ConfirmationAnswer::StateMachine(Permission::AllowOnce),
            )
            .unwrap();
        session
            .record_answer("request-2", ConfirmationAnswer::LiveHandled)
            .unwrap();

        let has_state_machine_answer = session
            .wait_for_all_confirmation_answers(&CancellationToken::new())
            .await;

        assert!(has_state_machine_answer);
    }

    #[tokio::test]
    async fn declined_and_cancelled_writes_release_approval_handles() -> Result<()> {
        use crate::agents::extension_manager::ExtensionSet;
        use crate::agents::StateMachineServices;
        use rmcp::model::CallToolRequestParams;
        use serde_json::json;

        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("note.txt"), "original")?;
        let services = StateMachineServices::for_tool_tests(dir.path().to_path_buf());
        let developer = serde_json::from_value(json!({"type": "platform", "name": "developer"}))?;
        let set = ExtensionSet::new("session", Some(dir.path().to_path_buf()), vec![developer])?;
        let tools = Arc::new(services.resolve_tools(&set).await);
        let state = SessionToolConfirmationState::new();
        *state.tool_snapshot.lock().unwrap() = Some(Arc::clone(&tools));
        let call: CallToolRequestParams = serde_json::from_value(json!({
            "name": "write",
            "arguments": {"path": "note.txt", "content": "updated"}
        }))?;

        for id in ["denied", "always-denied", "cancelled", "pending"] {
            state.register_request(id.to_string());
            tools.prepare_write_approval(id, &call).await?;
            assert!(tools.has_write_approval(id));
        }
        for (id, permission) in [
            ("denied", Permission::DenyOnce),
            ("always-denied", Permission::AlwaysDeny),
            ("cancelled", Permission::Cancel),
        ] {
            state.record_answer(id, ConfirmationAnswer::StateMachine(permission))?;
            assert!(!tools.has_write_approval(id));
            assert!(tools.has_write_approval("pending"));
        }

        let cancel = CancellationToken::new();
        cancel.cancel();
        assert!(state.wait_for_all_confirmation_answers(&cancel).await);
        assert!(!tools.has_write_approval("pending"));
        assert!(Arc::ptr_eq(&tools, &state.current_tool_snapshot().unwrap()));
        Ok(())
    }

    #[test]
    fn interrupted_turn_keeps_pending_requests_until_the_next_turn() {
        let coordinator = ToolConfirmationCoordinator::new();
        let session = coordinator.session("session");
        let guard = session.try_start_turn().unwrap();
        session.register_request("request".to_string());
        assert!(session.contains_request("request"));

        drop(guard);

        assert!(session.contains_request("request"));
        let next_turn = session.try_start_turn().unwrap();
        session.start_new_turn();
        assert!(!session.contains_request("request"));
        assert!(session.answer("request").is_none());
        drop(next_turn);
    }

    #[test]
    fn first_answer_is_immutable() {
        let coordinator = ToolConfirmationCoordinator::new();
        let session = coordinator.session("session");
        let _guard = session.try_start_turn().unwrap();
        session.register_request("request".to_string());
        session
            .record_answer(
                "request",
                ConfirmationAnswer::StateMachine(Permission::AllowOnce),
            )
            .unwrap();

        assert!(session
            .record_answer(
                "request",
                ConfirmationAnswer::StateMachine(Permission::DenyOnce),
            )
            .is_err());
        assert_eq!(
            session.answer("request"),
            Some(ConfirmationAnswer::StateMachine(Permission::AllowOnce))
        );
    }

    #[test]
    fn system_prompt_snapshot_persists_across_open_confirmations_and_clears_on_turn_end() {
        let coordinator = ToolConfirmationCoordinator::new();
        let session = coordinator.session("session");
        let guard = session.try_start_turn().unwrap();
        *session.system_prompt_snapshot().lock().unwrap() =
            Some(SystemPromptSnapshot::for_test("session", "pinned prompt"));
        session.register_request("request".to_string());

        // Dropping the guard while a confirmation is pending keeps the cached prompt.
        drop(guard);
        assert_eq!(
            session
                .system_prompt_snapshot()
                .lock()
                .unwrap()
                .as_ref()
                .map(SystemPromptSnapshot::system_prompt),
            Some("pinned prompt")
        );

        let resumed_guard = session.try_start_turn().unwrap();
        session.clear_confirmations();
        drop(resumed_guard);
        assert!(session.system_prompt_snapshot().lock().unwrap().is_none());
    }

    #[test]
    fn start_new_turn_and_clear_drop_system_prompt_snapshot() {
        let coordinator = ToolConfirmationCoordinator::new();
        let session = coordinator.session("session");
        let guard = session.try_start_turn().unwrap();
        *session.system_prompt_snapshot().lock().unwrap() =
            Some(SystemPromptSnapshot::for_test("session", "stale prompt"));
        session.register_request("request".to_string());
        drop(guard);

        // Even with a pending confirmation from an interrupted turn, start_new_turn clears all snapshots.
        let next_turn = session.try_start_turn().unwrap();
        session.start_new_turn();
        assert!(session.system_prompt_snapshot().lock().unwrap().is_none());
        assert!(session.tool_snapshot().lock().unwrap().is_none());
        assert!(!session.contains_request("request"));

        *session.system_prompt_snapshot().lock().unwrap() =
            Some(SystemPromptSnapshot::for_test("session", "manual clear"));
        session.clear_system_prompt_snapshot();
        assert!(session.system_prompt_snapshot().lock().unwrap().is_none());
        drop(next_turn);
    }
}
