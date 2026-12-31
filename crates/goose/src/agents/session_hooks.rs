use anyhow::Result;
use tokio_util::sync::CancellationToken;

use crate::agents::StateMachineServices;
use crate::conversation::message::Message;
use crate::hooks::{HookContext, HookEvent};
use crate::session::Session;

const ENTRY_HOOK_NOTE_SCOPE: &str = "entry_hook";
const SESSION_START_NOTE: &str = "session_start";

/// Records that a client fired `SessionStart` when it opened the session, so the first
/// prompt does not fire it again. Hidden from the user when the hooks printed no banner.
pub(crate) fn session_start_message(banners: &[String]) -> Message {
    let mut message = Message::assistant();
    if !banners.is_empty() {
        message = message.with_text(banners.join("\n"));
    }
    let mut message = message.with_visibility(!banners.is_empty(), false);
    message
        .metadata
        .set_operation_note(ENTRY_HOOK_NOTE_SCOPE, SESSION_START_NOTE, true.into());
    message
}

fn is_session_start_message(message: &Message) -> bool {
    message
        .metadata
        .operation_note(ENTRY_HOOK_NOTE_SCOPE, SESSION_START_NOTE)
        .is_some()
}

fn is_user_prompt(message: &Message) -> bool {
    message.role == rmcp::model::Role::User && !message.is_tool_response()
}

impl StateMachineServices {
    /// Whether any command hook is configured for `event`.
    ///
    /// Callers that race Ctrl+C use this so a session with no hooks does not
    /// install a signal listener.
    pub fn has_lifecycle_hooks(&self, event: HookEvent) -> bool {
        self.hook_manager.has_hooks(event)
    }

    /// Emit a lifecycle hook event with no extra context. Useful for events
    /// that have no matcher (e.g. `SessionStart`, `SessionEnd`).
    pub async fn emit_hook(&self, event: HookEvent, session_id: &str) {
        if !self.hook_manager.has_hooks(event) {
            return;
        }
        self.hook_manager
            .emit(event, HookContext::new(event, session_id))
            .await;
    }

    /// Fires `SessionStart` for a client opening the session and returns the hooks'
    /// banners, which the client shows before the first prompt.
    pub async fn emit_session_start(&self, session_id: &str) -> Result<Vec<String>> {
        let event = HookEvent::SessionStart;
        if !self.hook_manager.has_hooks(event) {
            return Ok(Vec::new());
        }
        let banners = self
            .hook_manager
            .emit_collecting_banners(event, HookContext::new(event, session_id))
            .await;
        self.session_manager
            .add_message(session_id, &session_start_message(&banners))
            .await?;
        Ok(banners)
    }

    /// Runs [`Self::emit_hooks_for_saved_prompt`] until `cancel` fires.
    ///
    /// `false` means the token won and the hook future was dropped, so its
    /// process group is killed before a pre-turn `SessionStart` or
    /// `UserPromptSubmit` can outlive the interrupt.
    pub(crate) async fn emit_pre_turn_hooks(
        &self,
        session_id: &str,
        cancel: &CancellationToken,
    ) -> Result<bool> {
        drive_pre_turn_hook(cancel, self.emit_hooks_for_saved_prompt(session_id))
            .await
            .map(|outcome| outcome.is_some())
    }

    pub(crate) async fn emit_hooks_for_saved_prompt(&self, session_id: &str) -> Result<()> {
        if !self.hook_manager.has_hooks(HookEvent::SessionStart)
            && !self.hook_manager.has_hooks(HookEvent::UserPromptSubmit)
        {
            return Ok(());
        }
        let session = self.session_manager.get_session(session_id, true).await?;
        let Some((prompt, earlier)) = session
            .conversation
            .as_ref()
            .and_then(|conversation| conversation.messages().split_last())
        else {
            return Ok(());
        };
        if !is_user_prompt(prompt) {
            return Ok(());
        }
        if !earlier.iter().any(|message| {
            is_session_start_message(message)
                || (is_user_prompt(message) && message.is_user_visible())
        }) {
            self.hook_manager
                .emit(
                    HookEvent::SessionStart,
                    HookContext::new(HookEvent::SessionStart, session_id)
                        .with_working_dir(session.working_dir.to_string_lossy()),
                )
                .await;
        }
        self.emit_user_prompt_submit(&session, prompt.agent_visible_content().as_concat_text())
            .await;
        Ok(())
    }

    pub(super) async fn emit_user_prompt_submit(&self, session: &Session, prompt: String) {
        if prompt.is_empty() {
            return;
        }
        self.hook_manager
            .emit(
                HookEvent::UserPromptSubmit,
                HookContext::new(HookEvent::UserPromptSubmit, &session.id)
                    .with_message(prompt)
                    .with_working_dir(session.working_dir.to_string_lossy()),
            )
            .await;
    }
}

/// Await a pre-turn hook, or drop it when `cancel` fires.
pub(crate) async fn drive_pre_turn_hook<T>(
    cancel: &CancellationToken,
    work: impl std::future::Future<Output = Result<T>>,
) -> Result<Option<T>> {
    match cancel.run_until_cancelled(work).await {
        Some(result) => result.map(Some),
        None => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    struct DropFlag(Arc<AtomicBool>);
    impl Drop for DropFlag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn cancelled_pre_turn_hook_is_dropped() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let dropped = Arc::new(AtomicBool::new(false));
        let flag = DropFlag(dropped.clone());
        let work = async move {
            let _flag = flag;
            std::future::pending::<Result<()>>().await
        };

        let outcome = drive_pre_turn_hook(&cancel, work)
            .await
            .expect("cancellation is not a hook error");
        assert!(outcome.is_none());
        assert!(
            dropped.load(Ordering::SeqCst),
            "cancelling before the turn stream must drop the hook future"
        );

        let cancel = CancellationToken::new();
        let value = drive_pre_turn_hook(&cancel, async { Ok::<_, anyhow::Error>(7) })
            .await
            .expect("a finished hook should complete");
        assert_eq!(value, Some(7));
    }
}
