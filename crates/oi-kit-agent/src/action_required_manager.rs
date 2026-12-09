use anyhow::Result;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{mpsc, Mutex, OwnedMutexGuard, RwLock};
use tokio::time::{sleep_until, Instant};
use tokio_util::sync::CancellationToken;
use tracing::warn;
use uuid::Uuid;

use oi_kit_provider_types::conversation::message::{Message, MessageContent};

const ACTION_REQUIRED_STREAM_CAPACITY: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub enum ElicitationOutcome {
    Accept(Value),
    Decline,
    Cancel,
}

struct PendingRequest {
    session_id: String,
    elicitation: PendingElicitation,
    stream: mpsc::WeakSender<Message>,
    response_tx: Option<tokio::sync::oneshot::Sender<ElicitationOutcome>>,
}

impl PendingRequest {
    fn is_active(&self) -> bool {
        self.elicitation.is_active()
            && self
                .stream
                .upgrade()
                .is_some_and(|sender| !sender.is_closed())
            && self.response_tx.as_ref().is_some_and(|tx| !tx.is_closed())
    }
}

#[derive(Clone)]
pub struct PendingElicitation {
    pub requester: Option<String>,
    closed: CancellationToken,
    deadline: Instant,
}

impl PendingElicitation {
    pub fn is_active(&self) -> bool {
        !self.closed.is_cancelled() && Instant::now() < self.deadline
    }

    pub async fn closed(&self) {
        tokio::select! {
            _ = self.closed.cancelled() => {}
            _ = sleep_until(self.deadline) => {}
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("Elicitation request is no longer active: {0}")]
pub struct InactiveElicitation(String);

#[derive(Clone)]
struct ActionRequiredStreamSender {
    sender: mpsc::Sender<Message>,
    requester: Option<String>,
}

pub struct PendingResponseClaim {
    request_id: String,
    pending: OwnedMutexGuard<PendingRequest>,
}

impl PendingResponseClaim {
    pub fn submit(mut self, response: ElicitationOutcome) -> Result<()> {
        let tx = self
            .pending
            .response_tx
            .take()
            .ok_or_else(|| InactiveElicitation(self.request_id.clone()))?;
        drop(self.pending);

        if tx.send(response).is_err() {
            return Err(InactiveElicitation(self.request_id).into());
        }

        Ok(())
    }
}

struct ForwardedRequest {
    parent_id: String,
    subagent_id: String,
    request_id: String,
}

pub struct ActionRequiredManager {
    pending: Arc<RwLock<HashMap<String, Arc<Mutex<PendingRequest>>>>>,
    action_required_senders: Mutex<HashMap<(String, String), ActionRequiredStreamSender>>,
    forwarded: std::sync::Mutex<HashMap<String, ForwardedRequest>>,
}

impl Default for ActionRequiredManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ActionRequiredManager {
    pub fn new() -> Self {
        Self {
            pending: Arc::new(RwLock::new(HashMap::new())),
            action_required_senders: Mutex::new(HashMap::new()),
            forwarded: std::sync::Mutex::new(HashMap::new()),
        }
    }

    pub fn forward(&self, parent_id: &str, subagent_id: &str, request_id: &str) -> String {
        let id = Uuid::new_v4().to_string();
        self.forwarded
            .lock()
            .expect("forwarded requests unavailable")
            .insert(
                id.clone(),
                ForwardedRequest {
                    parent_id: parent_id.to_string(),
                    subagent_id: subagent_id.to_string(),
                    request_id: request_id.to_string(),
                },
            );
        id
    }

    pub fn is_forwarded(&self, id: &str) -> bool {
        self.forwarded
            .lock()
            .expect("forwarded requests unavailable")
            .contains_key(id)
    }

    pub fn answered_request(&self, session_id: &str, request_id: &str) -> Result<(String, String)> {
        let forwarded = self
            .forwarded
            .lock()
            .expect("forwarded requests unavailable");
        match forwarded.get(request_id) {
            None => Ok((session_id.to_string(), request_id.to_string())),
            Some(request) if request.parent_id == session_id => {
                Ok((request.subagent_id.clone(), request.request_id.clone()))
            }
            Some(_) => Err(anyhow::anyhow!(
                "Request {request_id} was not forwarded to session {session_id}"
            )),
        }
    }

    pub fn forget_forwarded_from(&self, subagent_id: &str) {
        self.forwarded
            .lock()
            .expect("forwarded requests unavailable")
            .retain(|_, request| request.subagent_id != subagent_id);
    }

    pub async fn elicitation_requester(
        &self,
        session_id: &str,
        request_id: &str,
    ) -> Option<String> {
        self.pending_elicitation(session_id, request_id)
            .await?
            .requester
    }

    pub async fn pending_elicitation(
        &self,
        session_id: &str,
        request_id: &str,
    ) -> Option<PendingElicitation> {
        let (session_id, request_id) = self.answered_request(session_id, request_id).ok()?;
        let pending = self.pending_request(&request_id).await.ok()?;
        let pending = pending.lock().await;
        if pending.session_id != session_id || !pending.is_active() {
            return None;
        }
        Some(pending.elicitation.clone())
    }

    pub async fn request_and_wait(
        &self,
        session_id: String,
        tool_call_request_id: String,
        message: String,
        schema: Value,
        timeout_duration: Duration,
    ) -> Result<ElicitationOutcome> {
        self.request_and_wait_with_cancellation(
            session_id,
            tool_call_request_id,
            message,
            schema,
            timeout_duration,
            CancellationToken::new(),
        )
        .await
    }

    pub(crate) async fn request_and_wait_with_cancellation(
        &self,
        session_id: String,
        tool_call_request_id: String,
        message: String,
        schema: Value,
        timeout_duration: Duration,
        cancellation: CancellationToken,
    ) -> Result<ElicitationOutcome> {
        let sender = self
            .action_required_senders
            .lock()
            .await
            .get(&(session_id.clone(), tool_call_request_id.clone()))
            .cloned();

        let Some(ActionRequiredStreamSender { sender, requester }) = sender else {
            return Err(anyhow::anyhow!(
                "Tool call request not found for elicitation: {}",
                tool_call_request_id
            ));
        };

        let id = Uuid::new_v4().to_string();
        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let elicitation = PendingElicitation {
            requester,
            closed: cancellation.child_token(),
            deadline: Instant::now() + timeout_duration,
        };
        let notify_closed = elicitation.closed.clone().drop_guard();
        let pending_request = PendingRequest {
            session_id: session_id.clone(),
            elicitation: elicitation.clone(),
            stream: sender.downgrade(),
            response_tx: Some(tx),
        };
        let pending_request = Arc::new(Mutex::new(pending_request));

        self.pending
            .write()
            .await
            .insert(id.clone(), Arc::clone(&pending_request));

        let action_required_message = Message::assistant().with_content(
            MessageContent::action_required_elicitation(id.clone(), message, schema),
        );
        if let Err(error) = sender.try_send(action_required_message) {
            self.pending.write().await.remove(&id);
            let message = match error {
                mpsc::error::TrySendError::Full(_) => "stream is full",
                mpsc::error::TrySendError::Closed(_) => "stream closed",
            };
            return Err(anyhow::anyhow!(
                "Tool call action-required {message}: {tool_call_request_id}"
            ));
        }

        let response = tokio::select! {
            biased;
            response = &mut rx => Ok(response),
            _ = elicitation.closed.cancelled() => Err("Elicitation was cancelled"),
            _ = sender.closed() => Err("Tool call action-required stream closed"),
            _ = sleep_until(elicitation.deadline) => Err("Timeout waiting for user response"),
        };
        let result = match response {
            Ok(response) => Self::finish_waiting(&id, response),
            Err(error) => {
                let mut pending = pending_request.lock().await;
                if pending.response_tx.take().is_some() {
                    Err(anyhow::anyhow!("{error}"))
                } else {
                    drop(pending);
                    Self::finish_waiting(&id, rx.await)
                }
            }
        };
        drop(notify_closed);
        self.pending.write().await.remove(&id);

        result
    }

    pub async fn claim_response(
        &self,
        session_id: &str,
        request_id: &str,
    ) -> Result<PendingResponseClaim> {
        let pending_arc = self.pending_request(request_id).await?;
        let pending = pending_arc.lock_owned().await;

        if pending.session_id != session_id {
            return Err(anyhow::anyhow!(
                "Request {} belongs to session {}, not {}",
                request_id,
                pending.session_id,
                session_id
            ));
        }

        if !pending.is_active() {
            return Err(InactiveElicitation(request_id.to_string()).into());
        }

        Ok(PendingResponseClaim {
            request_id: request_id.to_string(),
            pending,
        })
    }

    async fn pending_request(&self, request_id: &str) -> Result<Arc<Mutex<PendingRequest>>> {
        let pending = self.pending.read().await;
        pending
            .get(request_id)
            .cloned()
            .ok_or_else(|| InactiveElicitation(request_id.to_string()).into())
    }

    fn finish_waiting(
        request_id: &str,
        response: Result<ElicitationOutcome, tokio::sync::oneshot::error::RecvError>,
    ) -> Result<ElicitationOutcome> {
        match response {
            Ok(user_data) => Ok(user_data),
            Err(_) => {
                warn!("Response channel closed for request: {}", request_id);
                Err(anyhow::anyhow!("Response channel closed"))
            }
        }
    }

    pub async fn register_action_required_stream(
        &self,
        session_id: String,
        tool_call_request_id: String,
    ) -> mpsc::Receiver<Message> {
        self.register_action_required_stream_for(session_id, tool_call_request_id, None)
            .await
    }

    pub(crate) async fn register_action_required_stream_for(
        &self,
        session_id: String,
        tool_call_request_id: String,
        requester: Option<String>,
    ) -> mpsc::Receiver<Message> {
        let (tx, rx) = mpsc::channel(ACTION_REQUIRED_STREAM_CAPACITY);
        self.action_required_senders.lock().await.insert(
            (session_id, tool_call_request_id),
            ActionRequiredStreamSender {
                sender: tx,
                requester,
            },
        );
        rx
    }

    pub async fn has_action_required_stream(
        &self,
        session_id: &str,
        tool_call_request_id: &str,
    ) -> bool {
        self.action_required_senders
            .lock()
            .await
            .contains_key(&(session_id.to_string(), tool_call_request_id.to_string()))
    }

    pub async fn unregister_action_required_stream(
        &self,
        session_id: &str,
        tool_call_request_id: &str,
    ) {
        self.action_required_senders
            .lock()
            .await
            .remove(&(session_id.to_string(), tool_call_request_id.to_string()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oi_kit_provider_types::conversation::message::ActionRequiredData;
    use serde_json::json;

    fn elicitation_id(message: &Message) -> String {
        match &message.content[0] {
            MessageContent::ActionRequired(action_required) => match &action_required.data {
                ActionRequiredData::Elicitation { id, .. } => id.clone(),
                _ => panic!("expected elicitation action-required message"),
            },
            _ => panic!("expected action-required message"),
        }
    }

    async fn recv_elicitation_message(rx: &mut mpsc::Receiver<Message>) -> Message {
        tokio::time::timeout(Duration::from_secs(1), rx.recv())
            .await
            .expect("timed out waiting for elicitation message")
            .expect("action-required stream closed")
    }

    #[tokio::test]
    async fn requester_follows_the_active_tool_call_and_forwarded_request() {
        let manager = Arc::new(ActionRequiredManager::new());
        let mut requests = Vec::new();
        for (tool_id, name) in [("tool-a", "Calendar"), ("tool-b", "Issue Tracker")] {
            let receiver = manager
                .register_action_required_stream_for(
                    "child".to_string(),
                    tool_id.to_string(),
                    Some(name.to_string()),
                )
                .await;
            let manager = manager.clone();
            let response = tokio::spawn(async move {
                manager
                    .request_and_wait(
                        "child".to_string(),
                        tool_id.to_string(),
                        "Requested by: Unrelated extension".to_string(),
                        json!({ "type": "object" }),
                        Duration::from_secs(5),
                    )
                    .await
            });
            requests.push((receiver, response, name));
        }

        for (mut receiver, response, name) in requests {
            let id = elicitation_id(&recv_elicitation_message(&mut receiver).await);
            let forwarded = manager.forward("parent", "child", &id);
            assert_eq!(manager.elicitation_requester("parent", &id).await, None);
            assert_eq!(
                manager.elicitation_requester("parent", &forwarded).await,
                Some(name.to_string())
            );
            manager
                .claim_response("child", &id)
                .await
                .unwrap()
                .submit(ElicitationOutcome::Cancel)
                .unwrap();
            assert_eq!(response.await.unwrap().unwrap(), ElicitationOutcome::Cancel);
            assert_eq!(
                manager.elicitation_requester("parent", &forwarded).await,
                None
            );
        }
    }

    #[tokio::test]
    async fn wrong_session_does_not_consume_pending_response() {
        let manager = Arc::new(ActionRequiredManager::new());
        let mut action_required_rx = manager
            .register_action_required_stream("session-a".to_string(), "tool-call-a".to_string())
            .await;
        let waiter = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .request_and_wait(
                        "session-a".to_string(),
                        "tool-call-a".to_string(),
                        "Need input".to_string(),
                        json!({ "type": "object" }),
                        Duration::from_secs(5),
                    )
                    .await
            })
        };

        let message = recv_elicitation_message(&mut action_required_rx).await;
        let request_id = elicitation_id(&message);

        let err = match manager.claim_response("session-b", &request_id).await {
            Ok(_) => panic!("wrong session should not claim pending response"),
            Err(error) => error,
        };
        assert!(err.to_string().contains("belongs to session session-a"));

        manager
            .claim_response("session-a", &request_id)
            .await
            .unwrap()
            .submit(ElicitationOutcome::Accept(json!({ "answer": "right" })))
            .unwrap();

        let response = waiter.await.unwrap().unwrap();
        assert_eq!(
            response,
            ElicitationOutcome::Accept(json!({ "answer": "right" }))
        );
    }

    #[tokio::test]
    async fn queued_requests_stop_being_active_on_expiry_and_peer_cancellation() {
        let manager = Arc::new(ActionRequiredManager::new());
        let mut streams = Vec::new();
        for (tool, requester, timeout) in [
            ("active", "Calendar", Duration::from_secs(5)),
            ("cancelled", "Issues", Duration::from_secs(5)),
            ("expired", "Notes", Duration::ZERO),
        ] {
            let receiver = manager
                .register_action_required_stream_for(
                    "session".into(),
                    tool.into(),
                    Some(requester.into()),
                )
                .await;
            let cancel = CancellationToken::new();
            let waiter = tokio::spawn({
                let manager = Arc::clone(&manager);
                let cancel = cancel.clone();
                async move {
                    manager
                        .request_and_wait_with_cancellation(
                            "session".into(),
                            tool.into(),
                            format!("Requested by: {tool}"),
                            json!({"type": "object"}),
                            timeout,
                            cancel,
                        )
                        .await
                }
            });
            streams.push((receiver, cancel, waiter));
        }

        let [(mut active, _, active_waiter), (mut cancelled, cancel, cancelled_waiter), (mut expired, _, expired_waiter)] =
            streams.try_into().ok().unwrap();
        let active_id = elicitation_id(&recv_elicitation_message(&mut active).await);
        let cancelled_id = elicitation_id(&recv_elicitation_message(&mut cancelled).await);
        let expired_id = elicitation_id(&recv_elicitation_message(&mut expired).await);
        let cancelled_prompt = manager
            .pending_elicitation("session", &cancelled_id)
            .await
            .unwrap();
        assert_eq!(cancelled_prompt.requester.as_deref(), Some("Issues"));
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), cancelled_prompt.closed())
            .await
            .unwrap();
        assert!(cancelled_waiter.await.unwrap().is_err());
        assert!(expired_waiter.await.unwrap().is_err());
        for stale_id in [&cancelled_id, &expired_id] {
            assert!(manager
                .pending_elicitation("session", stale_id)
                .await
                .is_none());
            assert!(manager.claim_response("session", stale_id).await.is_err());
        }

        assert_eq!(
            manager
                .elicitation_requester("session", &active_id)
                .await
                .as_deref(),
            Some("Calendar")
        );
        let answer = ElicitationOutcome::Accept(json!({"answer": "first request only"}));
        manager
            .claim_response("session", &active_id)
            .await
            .unwrap()
            .submit(answer.clone())
            .unwrap();
        assert_eq!(active_waiter.await.unwrap().unwrap(), answer);
    }

    #[tokio::test]
    async fn streams_only_requested_tool_call() {
        let manager = Arc::new(ActionRequiredManager::new());
        let mut stream_a = manager
            .register_action_required_stream("session-a".to_string(), "tool-call-a".to_string())
            .await;
        let mut stream_b = manager
            .register_action_required_stream("session-b".to_string(), "tool-call-b".to_string())
            .await;
        let waiter_a = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .request_and_wait(
                        "session-a".to_string(),
                        "tool-call-a".to_string(),
                        "Need input A".to_string(),
                        json!({ "type": "object" }),
                        Duration::from_secs(5),
                    )
                    .await
            })
        };
        let waiter_b = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .request_and_wait(
                        "session-b".to_string(),
                        "tool-call-b".to_string(),
                        "Need input B".to_string(),
                        json!({ "type": "object" }),
                        Duration::from_secs(5),
                    )
                    .await
            })
        };

        let message_a = recv_elicitation_message(&mut stream_a).await;
        let request_id_a = elicitation_id(&message_a);
        assert!(stream_a.try_recv().is_err());

        let message_b = recv_elicitation_message(&mut stream_b).await;
        let request_id_b = elicitation_id(&message_b);

        manager
            .claim_response("session-a", &request_id_a)
            .await
            .unwrap()
            .submit(ElicitationOutcome::Accept(json!({ "answer": "a" })))
            .unwrap();
        manager
            .claim_response("session-b", &request_id_b)
            .await
            .unwrap()
            .submit(ElicitationOutcome::Accept(json!({ "answer": "b" })))
            .unwrap();

        assert_eq!(
            waiter_a.await.unwrap().unwrap(),
            ElicitationOutcome::Accept(json!({ "answer": "a" }))
        );
        assert_eq!(
            waiter_b.await.unwrap().unwrap(),
            ElicitationOutcome::Accept(json!({ "answer": "b" }))
        );
    }

    #[tokio::test]
    async fn streams_are_namespaced_by_session() {
        let manager = Arc::new(ActionRequiredManager::new());
        let mut stream_a = manager
            .register_action_required_stream("session-a".to_string(), "tool-call-a".to_string())
            .await;
        let mut stream_b = manager
            .register_action_required_stream("session-b".to_string(), "tool-call-a".to_string())
            .await;
        let waiter_a = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .request_and_wait(
                        "session-a".to_string(),
                        "tool-call-a".to_string(),
                        "Need input A".to_string(),
                        json!({ "type": "object" }),
                        Duration::from_secs(5),
                    )
                    .await
            })
        };
        let waiter_b = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .request_and_wait(
                        "session-b".to_string(),
                        "tool-call-a".to_string(),
                        "Need input B".to_string(),
                        json!({ "type": "object" }),
                        Duration::from_secs(5),
                    )
                    .await
            })
        };

        let message_a = recv_elicitation_message(&mut stream_a).await;
        let request_id_a = elicitation_id(&message_a);
        let message_b = recv_elicitation_message(&mut stream_b).await;
        let request_id_b = elicitation_id(&message_b);

        manager
            .claim_response("session-a", &request_id_a)
            .await
            .unwrap()
            .submit(ElicitationOutcome::Accept(json!({ "answer": "a" })))
            .unwrap();
        manager
            .claim_response("session-b", &request_id_b)
            .await
            .unwrap()
            .submit(ElicitationOutcome::Accept(json!({ "answer": "b" })))
            .unwrap();

        assert_eq!(
            waiter_a.await.unwrap().unwrap(),
            ElicitationOutcome::Accept(json!({ "answer": "a" }))
        );
        assert_eq!(
            waiter_b.await.unwrap().unwrap(),
            ElicitationOutcome::Accept(json!({ "answer": "b" }))
        );
    }

    #[tokio::test]
    async fn claimed_response_can_complete_after_timeout_deadline() {
        let manager = Arc::new(ActionRequiredManager::new());
        let mut action_required_rx = manager
            .register_action_required_stream("session-a".to_string(), "tool-call-a".to_string())
            .await;
        let waiter = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .request_and_wait(
                        "session-a".to_string(),
                        "tool-call-a".to_string(),
                        "Need input".to_string(),
                        json!({ "type": "object" }),
                        Duration::from_millis(25),
                    )
                    .await
            })
        };

        let message = recv_elicitation_message(&mut action_required_rx).await;
        let request_id = elicitation_id(&message);

        let claim = manager
            .claim_response("session-a", &request_id)
            .await
            .unwrap();

        tokio::time::sleep(Duration::from_millis(50)).await;

        claim
            .submit(ElicitationOutcome::Accept(json!({ "answer": "late" })))
            .unwrap();

        assert_eq!(
            waiter.await.unwrap().unwrap(),
            ElicitationOutcome::Accept(json!({ "answer": "late" }))
        );
    }

    #[tokio::test]
    async fn request_and_wait_returns_decline_and_cancel_actions() {
        let manager = Arc::new(ActionRequiredManager::new());
        let mut decline_rx = manager
            .register_action_required_stream("session-a".to_string(), "tool-call-a".to_string())
            .await;
        let mut cancel_rx = manager
            .register_action_required_stream("session-b".to_string(), "tool-call-b".to_string())
            .await;
        let decline_waiter = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .request_and_wait(
                        "session-a".to_string(),
                        "tool-call-a".to_string(),
                        "Need input A".to_string(),
                        json!({ "type": "object" }),
                        Duration::from_secs(5),
                    )
                    .await
            })
        };
        let cancel_waiter = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .request_and_wait(
                        "session-b".to_string(),
                        "tool-call-b".to_string(),
                        "Need input B".to_string(),
                        json!({ "type": "object" }),
                        Duration::from_secs(5),
                    )
                    .await
            })
        };

        let decline_message = recv_elicitation_message(&mut decline_rx).await;
        let decline_request_id = elicitation_id(&decline_message);
        let cancel_message = recv_elicitation_message(&mut cancel_rx).await;
        let cancel_request_id = elicitation_id(&cancel_message);

        manager
            .claim_response("session-a", &decline_request_id)
            .await
            .unwrap()
            .submit(ElicitationOutcome::Decline)
            .unwrap();
        manager
            .claim_response("session-b", &cancel_request_id)
            .await
            .unwrap()
            .submit(ElicitationOutcome::Cancel)
            .unwrap();

        assert_eq!(
            decline_waiter.await.unwrap().unwrap(),
            ElicitationOutcome::Decline
        );
        assert_eq!(
            cancel_waiter.await.unwrap().unwrap(),
            ElicitationOutcome::Cancel
        );
    }

    #[tokio::test]
    async fn missing_tool_call_stream_errors() {
        let manager = Arc::new(ActionRequiredManager::new());

        let result = manager
            .request_and_wait(
                "session-a".to_string(),
                "missing-tool-call".to_string(),
                "Need input".to_string(),
                json!({ "type": "object" }),
                Duration::from_secs(5),
            )
            .await;

        let err = result.expect_err("request should fail without a registered stream");
        assert!(err
            .to_string()
            .contains("Tool call request not found for elicitation"));
    }

    #[tokio::test]
    async fn closed_tool_call_stream_errors() {
        let manager = Arc::new(ActionRequiredManager::new());
        let rx = manager
            .register_action_required_stream("session-a".to_string(), "tool-call-a".to_string())
            .await;
        drop(rx);

        let result = manager
            .request_and_wait(
                "session-a".to_string(),
                "tool-call-a".to_string(),
                "Need input".to_string(),
                json!({ "type": "object" }),
                Duration::from_secs(5),
            )
            .await;

        let err = result.expect_err("request should fail when stream is closed");
        assert!(err
            .to_string()
            .contains("Tool call action-required stream closed"));
    }

    #[tokio::test]
    async fn full_tool_call_stream_rejects_without_pending_state() {
        let manager = Arc::new(ActionRequiredManager::new());
        let mut action_required_rx = manager
            .register_action_required_stream("session-a".to_string(), "tool-call-a".to_string())
            .await;

        for index in 0..ACTION_REQUIRED_STREAM_CAPACITY {
            let result = manager
                .request_and_wait(
                    "session-a".to_string(),
                    "tool-call-a".to_string(),
                    format!("Fill queue {index}"),
                    json!({ "type": "object" }),
                    Duration::ZERO,
                )
                .await;
            assert!(result.is_err());
        }

        assert!(manager.pending.read().await.is_empty());

        let result = tokio::time::timeout(
            Duration::from_millis(100),
            manager.request_and_wait(
                "session-a".to_string(),
                "tool-call-a".to_string(),
                "Rejected while queue is full".to_string(),
                json!({ "type": "object" }),
                Duration::from_secs(5),
            ),
        )
        .await
        .expect("full-stream rejection must not wait for response timeout");

        assert!(result
            .expect_err("full stream should reject another elicitation")
            .to_string()
            .contains("Tool call action-required stream is full"));
        assert!(manager.pending.read().await.is_empty());

        recv_elicitation_message(&mut action_required_rx).await;
        let waiter = {
            let manager = manager.clone();
            tokio::spawn(async move {
                manager
                    .request_and_wait(
                        "session-a".to_string(),
                        "tool-call-a".to_string(),
                        "Admitted after capacity is available".to_string(),
                        json!({ "type": "object" }),
                        Duration::from_secs(5),
                    )
                    .await
            })
        };

        for _ in 1..ACTION_REQUIRED_STREAM_CAPACITY {
            recv_elicitation_message(&mut action_required_rx).await;
        }
        let admitted = recv_elicitation_message(&mut action_required_rx).await;
        manager
            .claim_response("session-a", &elicitation_id(&admitted))
            .await
            .unwrap()
            .submit(ElicitationOutcome::Accept(json!({ "answer": "accepted" })))
            .unwrap();

        assert_eq!(
            waiter.await.unwrap().unwrap(),
            ElicitationOutcome::Accept(json!({ "answer": "accepted" }))
        );
    }
}
