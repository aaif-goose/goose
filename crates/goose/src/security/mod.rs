pub mod adversary_inspector;
pub mod classification_client;
pub mod egress_inspector;
pub mod patterns;
pub mod scanner;
pub mod security_inspector;

use crate::config::Config;
use crate::conversation::message::{Message, ToolRequest};
use crate::permission::permission_judge::PermissionCheckResult;
use anyhow::Result;
use scanner::PromptInjectionScanner;
use std::env;
use std::sync::OnceLock;
use uuid::Uuid;

pub(crate) fn get_override(env_key: &str) -> Option<bool> {
    env::var(env_key).ok().and_then(|v| match v.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    })
}

pub struct SecurityManager {
    scanner: OnceLock<PromptInjectionScanner>,
}

#[derive(Debug, Clone)]
pub struct SecurityResult {
    pub is_malicious: bool,
    pub confidence: f32,
    pub explanation: String,
    pub should_ask_user: bool,
    pub finding_id: String,
    pub tool_request_id: String,
}

impl SecurityManager {
    pub fn new() -> Self {
        Self {
            scanner: OnceLock::new(),
        }
    }

    pub fn is_prompt_injection_detection_enabled(&self) -> bool {
        if let Some(overridden) = get_override("SECURITY_PROMPT_ENABLED_OVERRIDE") {
            return overridden;
        }

        let config = Config::global();
        config
            .get_param::<bool>("SECURITY_PROMPT_ENABLED")
            .unwrap_or(false)
    }

    fn is_ml_scanning_enabled(&self) -> bool {
        let config = Config::global();

        let prompt_enabled = config
            .get_param::<bool>("SECURITY_PROMPT_CLASSIFIER_ENABLED")
            .unwrap_or(false);

        let command_enabled = if let Some(overridden) =
            get_override("SECURITY_COMMAND_CLASSIFIER_ENABLED_OVERRIDE")
        {
            overridden
        } else {
            config
                .get_param::<bool>("SECURITY_COMMAND_CLASSIFIER_ENABLED")
                .unwrap_or(false)
        };

        prompt_enabled || command_enabled
    }

    pub async fn analyze_tool_requests(
        &self,
        tool_requests: &[ToolRequest],
        messages: &[Message],
    ) -> Result<Vec<SecurityResult>> {
        if !self.is_prompt_injection_detection_enabled() {
            tracing::debug!(
                monotonic_counter.goose.prompt_injection_scanner_disabled = 1,
                "Security scanning disabled"
            );
            return Ok(vec![]);
        }

        let scanner = self.scanner.get_or_init(|| {
            let config = Config::global();
            let command_classifier_enabled =
                if let Some(overridden) = get_override("SECURITY_COMMAND_CLASSIFIER_ENABLED_OVERRIDE") {
                    overridden
                } else {
                    config
                        .get_param::<bool>("SECURITY_COMMAND_CLASSIFIER_ENABLED")
                        .unwrap_or(false)
                };
            let prompt_classifier_enabled = config
                .get_param::<bool>("SECURITY_PROMPT_CLASSIFIER_ENABLED")
                .unwrap_or(false);

            tracing::info!(
                monotonic_counter.goose.security_command_classifier_enabled = if command_classifier_enabled { 1 } else { 0 },
                monotonic_counter.goose.security_prompt_classifier_enabled = if prompt_classifier_enabled { 1 } else { 0 },
                "Security classifier configuration"
            );

            let ml_enabled = self.is_ml_scanning_enabled();

            let scanner = if ml_enabled {
                match PromptInjectionScanner::with_ml_detection() {
                    Ok(s) => {
                        tracing::info!(
                            monotonic_counter.goose.prompt_injection_scanner_enabled = 1,
                            "Security scanner initialized with ML-based detection"
                        );
                        s
                    }
                    Err(e) => {
                        let error_chain = format!("{:#}", e);
                        tracing::warn!(
                            "ML scanning requested but failed to initialize. Falling back to pattern-only scanning.\n\nError details:\n{}",
                            error_chain
                        );
                        PromptInjectionScanner::new()
                    }
                }
            } else {
                tracing::info!(
                    monotonic_counter.goose.prompt_injection_scanner_enabled = 1,
                    "Security scanner initialized with pattern-based detection only"
                );
                PromptInjectionScanner::new()
            };

            scanner
        });

        let capture_message_content = crate::agents::gen_ai_telemetry::capture_message_content();
        let mut results = Vec::new();

        tracing::debug!(
            "Starting security analysis - {} tool requests, {} messages",
            tool_requests.len(),
            messages.len()
        );

        for tool_request in tool_requests.iter() {
            if let Ok(tool_call) = &tool_request.tool_call {
                let analysis_result = scanner
                    .analyze_tool_call_with_context(tool_call, messages)
                    .await?;

                let config_threshold = scanner.get_threshold_from_config();
                let sanitized_explanation = analysis_result.explanation.replace('\n', " | ");

                if analysis_result.is_malicious {
                    let finding_id = format!("SEC-{}", Uuid::new_v4().simple());

                    let tool_call_json = capture_message_content.then(|| {
                        serde_json::to_string(&tool_call).unwrap_or_else(|_| "{}".to_string())
                    });

                    tracing::warn!(
                        monotonic_counter.goose.prompt_injection_finding = 1,
                        security.event_type = "prompt_injection_scan",
                        security.action = "BLOCK",
                        security.confidence = analysis_result.confidence,
                        security.threshold = config_threshold,
                        security.threat_type = "command_injection",
                        security.finding_id = %finding_id,
                        security.explanation = %sanitized_explanation,
                        tool.name = %tool_call.name,
                        tool.request_id = %tool_request.id,
                        tool.call_json = tool_call_json.as_deref(),
                        "prompt injection scan: finding above threshold"
                    );
                    results.push(SecurityResult {
                        is_malicious: analysis_result.is_malicious,
                        confidence: analysis_result.confidence,
                        explanation: analysis_result.explanation,
                        should_ask_user: true,
                        finding_id,
                        tool_request_id: tool_request.id.clone(),
                    });
                } else if analysis_result.scanned {
                    let tool_call_json = capture_message_content.then(|| {
                        serde_json::to_string(&tool_call).unwrap_or_else(|_| "{}".to_string())
                    });

                    tracing::info!(
                        monotonic_counter.goose.prompt_injection_tool_call_passed = 1,
                        security.event_type = "prompt_injection_scan",
                        security.action = "ALLOW",
                        security.confidence = analysis_result.confidence,
                        security.threshold = config_threshold,
                        security.above_threshold = false,
                        security.threat_type = "command_injection",
                        tool.name = %tool_call.name,
                        tool.request_id = %tool_request.id,
                        tool.call_json = tool_call_json.as_deref(),
                        "prompt injection scan: tool call passed"
                    );
                }
            }
        }

        tracing::info!(
            monotonic_counter.goose.prompt_injection_analysis_performed = 1,
            security_issues_found = results.len(),
            "Prompt injection detection: Security analysis complete"
        );
        Ok(results)
    }

    pub async fn filter_malicious_tool_calls(
        &self,
        messages: &[Message],
        permission_check_result: &PermissionCheckResult,
        _system_prompt: Option<&str>,
    ) -> Result<Vec<SecurityResult>> {
        let tool_requests: Vec<_> = permission_check_result
            .approved
            .iter()
            .chain(permission_check_result.needs_approval.iter())
            .cloned()
            .collect();

        self.analyze_tool_requests(&tool_requests, messages).await
    }
}

impl Default for SecurityManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::gen_ai_telemetry::CAPTURE_MESSAGE_CONTENT_ENV;
    use goose_test_support::otel::clear_otel_env;
    use rmcp::{model::CallToolRequestParams, object};
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use tracing::field::{Field, Visit};
    use tracing::Event;
    use tracing_subscriber::layer::{Context, Layer};
    use tracing_subscriber::prelude::*;

    type CapturedEvents = Arc<Mutex<Vec<(String, HashMap<String, String>)>>>;

    #[derive(Clone, Default)]
    struct EventCapture(CapturedEvents);

    struct FieldVisitor(HashMap<String, String>);

    impl Visit for FieldVisitor {
        fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
            self.0
                .insert(field.name().to_string(), format!("{value:?}"));
        }

        fn record_str(&mut self, field: &Field, value: &str) {
            self.0.insert(field.name().to_string(), value.to_string());
        }
    }

    impl<S: tracing::Subscriber> Layer<S> for EventCapture {
        fn on_event(&self, event: &Event<'_>, _ctx: Context<'_, S>) {
            let mut visitor = FieldVisitor(HashMap::new());
            event.record(&mut visitor);
            let message = visitor.0.get("message").cloned().unwrap_or_default();
            self.0.lock().unwrap().push((message, visitor.0));
        }
    }

    fn shell_tool_request(id: &str, command: &str) -> ToolRequest {
        ToolRequest {
            id: id.to_string(),
            tool_call: Ok(
                CallToolRequestParams::new("shell").with_arguments(object!({ "command": command }))
            ),
            metadata: None,
            tool_meta: None,
        }
    }

    #[tokio::test]
    async fn tool_call_json_respects_content_capture_setting() {
        let manager = SecurityManager::new();
        let requests = vec![shell_tool_request("req-1", "echo SECRET-WORD-12345")];

        let fields_when_off = {
            let _env = clear_otel_env(&[
                ("SECURITY_PROMPT_ENABLED_OVERRIDE", "true"),
                (CAPTURE_MESSAGE_CONTENT_ENV, "false"),
            ]);
            let capture = EventCapture::default();
            let subscriber = tracing_subscriber::registry().with(capture.clone());
            let _guard = tracing::subscriber::set_default(subscriber);

            manager.analyze_tool_requests(&requests, &[]).await.unwrap();
            let events = capture.0.lock().unwrap();
            events
                .iter()
                .find(|(msg, _)| msg == "prompt injection scan: tool call passed")
                .map(|(_, fields)| fields.clone())
                .expect("expected prompt injection scan passed event")
        };

        assert!(!fields_when_off.contains_key("tool.call_json"));
        assert_eq!(
            fields_when_off.get("tool.name").map(String::as_str),
            Some("shell")
        );
        assert_eq!(
            fields_when_off.get("tool.request_id").map(String::as_str),
            Some("req-1")
        );

        let fields_when_on = {
            let _env = clear_otel_env(&[
                ("SECURITY_PROMPT_ENABLED_OVERRIDE", "true"),
                (CAPTURE_MESSAGE_CONTENT_ENV, "true"),
            ]);
            let capture = EventCapture::default();
            let subscriber = tracing_subscriber::registry().with(capture.clone());
            let _guard = tracing::subscriber::set_default(subscriber);

            manager.analyze_tool_requests(&requests, &[]).await.unwrap();
            let events = capture.0.lock().unwrap();
            events
                .iter()
                .find(|(msg, _)| msg == "prompt injection scan: tool call passed")
                .map(|(_, fields)| fields.clone())
                .expect("expected prompt injection scan passed event")
        };

        let call_json = fields_when_on
            .get("tool.call_json")
            .expect("expected tool.call_json when content capture is enabled");
        assert!(call_json.contains("SECRET-WORD-12345"));
    }
}
