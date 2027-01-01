use anyhow::Result;
use oi_kit_provider_types::conversation::message::{Message, MessageContent, MessageMetadata};
use oi_kit_provider_types::conversation::token_usage::ProviderUsage;
use oi_kit_provider_types::errors::ProviderError;
use serde::Serialize;
use tracing::warn;

use crate::format::format_message_for_compacting;
use crate::model::{CompactionModel, TokenEstimator};
use crate::structured::StructuredSummary;
use crate::templates::{render, Templates};

const REMOVAL_PERCENTAGES: [u32; 5] = [0, 10, 20, 50, 100];

const SUMMARIZE_REQUEST_TEXT: &str =
    "Please summarize the conversation history provided in the system prompt.";

#[derive(Serialize)]
struct SummarizeContext {
    messages: String,
}

#[derive(Debug)]
pub struct Summary {
    pub message: Message,
    pub usage: ProviderUsage,
    /// Whether the provider supplied token counts or cost before any estimation.
    pub has_reported_usage: bool,
}

#[derive(Debug)]
pub struct UnusableSummaryError {
    pub usage: ProviderUsage,
    pub has_reported_usage: bool,
    reason: &'static str,
}

impl std::fmt::Display for UnusableSummaryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Failed to compact: {}", self.reason)
    }
}

impl std::error::Error for UnusableSummaryError {}

fn has_tool_response(msg: &Message) -> bool {
    msg.content
        .iter()
        .any(|c| matches!(c, MessageContent::ToolResponse(_)))
}

/// Drops tool responses from the middle outwards, where context is least
/// likely to matter, to fit an oversized history into the summarizer.
fn filter_tool_responses(messages: &[Message], remove_percent: u32) -> Vec<&Message> {
    if remove_percent == 0 {
        return messages.iter().collect();
    }

    let tool_indices: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, msg)| has_tool_response(msg))
        .map(|(i, _)| i)
        .collect();

    if tool_indices.is_empty() {
        return messages.iter().collect();
    }

    let num_to_remove = ((tool_indices.len() * remove_percent as usize) / 100).max(1);
    let middle = tool_indices.len() / 2;
    let mut indices_to_remove = Vec::new();

    for i in 0..num_to_remove {
        let offset = i / 2;
        if i % 2 == 0 {
            if middle + offset < tool_indices.len() {
                indices_to_remove.push(tool_indices[middle + offset]);
            }
        } else if middle > offset {
            indices_to_remove.push(tool_indices[middle - offset - 1]);
        }
    }

    messages
        .iter()
        .enumerate()
        .filter(|(i, _)| !indices_to_remove.contains(i))
        .map(|(_, msg)| msg)
        .collect()
}

pub fn summary_message(response_text: &str, summary_template: &str) -> Message {
    let text = match StructuredSummary::parse(response_text)
        .map(|summary| summary.render_with(summary_template))
    {
        Some(Ok(rendered)) if !rendered.trim().is_empty() => rendered,
        Some(Ok(_)) => {
            warn!("Structured compaction summary rendered empty (broken template override?), keeping raw output");
            response_text.to_string()
        }
        Some(Err(e)) => {
            warn!("Failed to render structured compaction summary, keeping raw output: {e}");
            response_text.to_string()
        }
        None => response_text.to_string(),
    };
    Message::user()
        .with_text(text)
        .with_metadata(MessageMetadata::agent_only().with_compaction_summary())
}

async fn ensure_usage_tokens(
    usage: &mut ProviderUsage,
    estimator: &dyn TokenEstimator,
    system_prompt: &str,
    request: &[Message],
    response: &Message,
) {
    if usage.usage.input_tokens.is_none() {
        let count = estimator.count_chat_tokens(system_prompt, request).await;
        usage.usage.input_tokens = Some(count as i64);
    }
    if usage.usage.output_tokens.is_none() {
        let text = response
            .content
            .iter()
            .map(|c| format!("{}", c))
            .collect::<Vec<_>>()
            .join(" ");
        let count = estimator.count_text_tokens(&text).await;
        usage.usage.output_tokens = Some(count as i64);
    }
    if let (Some(input), Some(output)) = (usage.usage.input_tokens, usage.usage.output_tokens) {
        usage.usage.total_tokens = Some(input + output);
    }
}

pub async fn summarize(
    model: &dyn CompactionModel,
    estimator: Option<&dyn TokenEstimator>,
    templates: &Templates,
    messages: &[Message],
) -> Result<Summary> {
    let request = vec![Message::user().with_text(SUMMARIZE_REQUEST_TEXT)];
    let has_tool_responses = messages.iter().any(has_tool_response);

    for (attempt, &remove_percent) in REMOVAL_PERCENTAGES.iter().enumerate() {
        let filtered = filter_tool_responses(messages, remove_percent);
        let context = SummarizeContext {
            messages: filtered
                .iter()
                .map(|&msg| format_message_for_compacting(msg))
                .collect::<Vec<_>>()
                .join("\n"),
        };
        let system_prompt = render(&templates.compaction, &context)?;

        match model.complete(&system_prompt, &request).await {
            Ok((response, mut usage)) => {
                let has_reported_usage = usage.usage != Default::default() || usage.cost.is_some();
                // Usage must reflect the raw model output (billable tokens),
                // not the smaller rendered summary.
                if let Some(estimator) = estimator {
                    ensure_usage_tokens(&mut usage, estimator, &system_prompt, &request, &response)
                        .await;
                }

                let summary_text = response.as_concat_text();
                let reason = if response.metadata.output_token_limit_reached {
                    "the model reached its output token limit while summarizing"
                } else if summary_text.trim().is_empty() {
                    "the model returned an empty summary"
                } else {
                    return Ok(Summary {
                        message: summary_message(&summary_text, &templates.summary),
                        usage,
                        has_reported_usage,
                    });
                };
                return Err(UnusableSummaryError {
                    usage,
                    has_reported_usage,
                    reason,
                }
                .into());
            }
            Err(ProviderError::ContextLengthExceeded(_)) if !has_tool_responses => {
                return Err(anyhow::anyhow!(
                    "Failed to compact: the base prompt (system prompt, tool schemas, and conversation) exceeds the model's effective context window, and there are no tool responses to remove. Use a model or configuration with a larger usable context, disable some extensions to reduce the tool-schema payload, or start a new session."
                ));
            }
            Err(ProviderError::ContextLengthExceeded(_))
                if attempt < REMOVAL_PERCENTAGES.len() - 1 => {}
            Err(ProviderError::ContextLengthExceeded(_)) => {
                return Err(anyhow::anyhow!(
                    "Failed to compact: context limit exceeded even after removing all tool responses"
                ));
            }
            Err(e) => return Err(e.into()),
        }
    }

    Err(anyhow::anyhow!(
        "Unexpected: exhausted all attempts without returning"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::CompactionModel;
    use crate::templates::Templates;
    use async_trait::async_trait;
    use oi_kit_provider_types::conversation::token_usage::Usage;
    use rmcp::model::CallToolResult;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct OverflowingModel {
        request_count: AtomicUsize,
    }

    impl OverflowingModel {
        fn new() -> Self {
            Self {
                request_count: AtomicUsize::new(0),
            }
        }

        fn request_count(&self) -> usize {
            self.request_count.load(Ordering::Relaxed)
        }
    }

    #[async_trait]
    impl CompactionModel for OverflowingModel {
        async fn complete(
            &self,
            _system: &str,
            _messages: &[Message],
        ) -> Result<(Message, ProviderUsage), ProviderError> {
            self.request_count.fetch_add(1, Ordering::Relaxed);
            Err(ProviderError::ContextLengthExceeded(
                "Prompt exceeds context limit".to_string(),
            ))
        }
    }

    #[tokio::test]
    async fn summarize_without_tool_responses_fails_fast() {
        let model = OverflowingModel::new();
        let messages = vec![Message::user().with_text("oversized conversation")];

        let error = summarize(&model, None, &Templates::default(), &messages)
            .await
            .unwrap_err();
        let error_message = error.to_string();

        assert_eq!(model.request_count(), 1);
        assert!(error_message.contains("there are no tool responses to remove"));
        assert!(!error_message.contains("even after removing all tool responses"));
        assert!(error_message.contains("larger usable context"));
        assert!(error_message.contains("disable some extensions"));
        assert!(error_message.contains("start a new session"));
    }

    #[tokio::test]
    async fn summarize_with_tool_responses_preserves_exhausted_removal_error() {
        let model = OverflowingModel::new();
        let messages = vec![
            Message::user().with_text("please read the file"),
            Message::user().with_tool_response(
                "tool_0",
                Ok(CallToolResult::success(vec![
                    rmcp::model::ContentBlock::text("contents"),
                ])),
            ),
        ];

        let error = summarize(&model, None, &Templates::default(), &messages)
            .await
            .unwrap_err();

        assert_eq!(model.request_count(), REMOVAL_PERCENTAGES.len());
        assert_eq!(
            error.to_string(),
            "Failed to compact: context limit exceeded even after removing all tool responses"
        );
    }

    struct FixedReplyModel(Message);

    #[async_trait]
    impl CompactionModel for FixedReplyModel {
        async fn complete(
            &self,
            _system: &str,
            _messages: &[Message],
        ) -> Result<(Message, ProviderUsage), ProviderError> {
            Ok((
                self.0.clone(),
                ProviderUsage::new(
                    "fake-model".to_string(),
                    Usage {
                        output_tokens: Some(5),
                        ..Usage::default()
                    },
                ),
            ))
        }
    }

    async fn assert_rejects_summary(reply: Message, expected_error: &str) {
        let messages = vec![Message::user().with_text("please read the file")];
        let error = summarize(
            &FixedReplyModel(reply),
            None,
            &Templates::default(),
            &messages,
        )
        .await
        .expect_err("unusable model reply was accepted as a summary");
        assert!(
            error.to_string().contains(expected_error),
            "unexpected error: {error}"
        );
        let unusable = error
            .downcast_ref::<UnusableSummaryError>()
            .expect("unusable summary should keep the provider usage");
        assert_eq!(unusable.usage.usage.output_tokens, Some(5));
    }

    #[tokio::test]
    async fn summarize_rejects_empty_reply() {
        assert_rejects_summary(Message::assistant().with_text(""), "empty summary").await;
    }

    #[tokio::test]
    async fn summarize_rejects_whitespace_reply() {
        assert_rejects_summary(Message::assistant().with_text(" \n\t"), "empty summary").await;
    }

    #[tokio::test]
    async fn summarize_rejects_output_limited_reply_with_text() {
        let mut reply = Message::assistant().with_text("Partial summary");
        reply.metadata.output_token_limit_reached = true;
        assert_rejects_summary(reply, "output token limit").await;
    }

    struct RejectSubstringModel {
        rejected: &'static str,
        request_count: AtomicUsize,
    }

    impl RejectSubstringModel {
        fn new(rejected: &'static str) -> Self {
            Self {
                rejected,
                request_count: AtomicUsize::new(0),
            }
        }

        fn request_count(&self) -> usize {
            self.request_count.load(Ordering::Relaxed)
        }
    }

    #[async_trait]
    impl CompactionModel for RejectSubstringModel {
        async fn complete(
            &self,
            system: &str,
            _messages: &[Message],
        ) -> Result<(Message, ProviderUsage), ProviderError> {
            self.request_count.fetch_add(1, Ordering::Relaxed);
            if system.contains(self.rejected) {
                return Err(ProviderError::ContextLengthExceeded(
                    "Prompt exceeds context limit".to_string(),
                ));
            }
            Ok((
                Message::assistant().with_text("Compacted summary"),
                ProviderUsage::new("test-model".to_string(), Usage::default()),
            ))
        }
    }

    fn tool_response_message(id: &str, text: &str) -> Message {
        let content = vec![rmcp::model::ContentBlock::text(text)];
        Message::user().with_tool_response(id, Ok(CallToolResult::success(content)))
    }

    fn remaining_tool_ids<'a>(messages: &[&'a Message]) -> Vec<&'a str> {
        messages
            .iter()
            .flat_map(|msg| msg.content.iter())
            .filter_map(|content| match content {
                MessageContent::ToolResponse(res) => Some(res.id.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn filter_tool_responses_removes_all_at_100_percent() {
        for count in 1..=6 {
            let mut messages = vec![Message::user().with_text("start")];
            for i in 0..count {
                messages.push(tool_response_message(&format!("tool_{i}"), "output"));
            }
            messages.push(Message::user().with_text("end"));

            let filtered = filter_tool_responses(&messages, 100);
            assert!(
                remaining_tool_ids(&filtered).is_empty(),
                "expected all {count} tool responses removed at 100%"
            );
            assert_eq!(filtered.len(), 2);
        }
    }

    #[test]
    fn filter_tool_responses_removes_middle_outward_for_odd_counts() {
        let single = vec![
            Message::user().with_text("start"),
            tool_response_message("tool_0", "output"),
        ];
        let filtered = filter_tool_responses(&single, 10);
        assert!(remaining_tool_ids(&filtered).is_empty());

        let three = vec![
            tool_response_message("tool_0", "a"),
            tool_response_message("tool_1", "b"),
            tool_response_message("tool_2", "c"),
        ];
        let filtered = filter_tool_responses(&three, 10);
        let ids = remaining_tool_ids(&filtered);
        assert_eq!(ids, ["tool_0", "tool_2"]);

        let five = vec![
            tool_response_message("tool_0", "a"),
            tool_response_message("tool_1", "b"),
            tool_response_message("tool_2", "c"),
            tool_response_message("tool_3", "d"),
            tool_response_message("tool_4", "e"),
        ];
        let filtered = filter_tool_responses(&five, 50);
        let ids = remaining_tool_ids(&filtered);
        assert_eq!(ids, ["tool_0", "tool_3", "tool_4"]);
    }

    #[tokio::test]
    async fn summarize_recovers_by_removing_single_or_last_tool_response() -> Result<()> {
        let templates = Templates::default();

        let single_model = RejectSubstringModel::new("oversized_single");
        let single_messages = vec![
            Message::user().with_text("read log"),
            tool_response_message("tool_0", "oversized_single"),
        ];
        let summary = summarize(&single_model, None, &templates, &single_messages).await?;
        assert_eq!(single_model.request_count(), 2);
        assert_eq!(summary.message.as_concat_text(), "Compacted summary");

        let odd_model = RejectSubstringModel::new("oversized_last");
        let odd_messages = vec![
            Message::user().with_text("run commands"),
            tool_response_message("tool_0", "small_0"),
            tool_response_message("tool_1", "small_1"),
            tool_response_message("tool_2", "oversized_last"),
        ];
        let summary = summarize(&odd_model, None, &templates, &odd_messages).await?;
        assert_eq!(odd_model.request_count(), REMOVAL_PERCENTAGES.len());
        assert_eq!(summary.message.as_concat_text(), "Compacted summary");

        Ok(())
    }
}
