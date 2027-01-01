use crate::conversation::token_usage::ProviderUsage;
use crate::images::ImageFormat;
use anyhow::Result;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::api_client::{ApiClient, AuthMethod, RequestBuilderDecorator, TlsConfig};
use crate::base::{ConfigKey, MessageStream, Provider, ProviderMetadata};
use crate::conversation::message::Message;
use crate::errors::ProviderError;
use crate::formats::snowflake::{create_request, get_usage, response_to_message};
use crate::openai_compatible::handle_status;
use crate::retry::ProviderRetry;
use crate::utils::get_model;

use crate::model::ModelConfig;
use crate::request_log::{start_log, LoggerHandleExt};
use rmcp::model::Tool;

const SNOWFLAKE_PROVIDER_NAME: &str = "snowflake";
const SNOWFLAKE_CATALOG_PROVIDER_ID: &str = "snowflake-cortex";

pub const SNOWFLAKE_DOC_URL: &str =
    "https://docs.snowflake.com/user-guide/snowflake-cortex/aisql#choosing-a-model";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SnowflakeAuth {
    Token(String),
}

impl SnowflakeAuth {
    pub fn token(token: String) -> Self {
        Self::Token(token)
    }
}

#[derive(Debug, serde::Serialize)]
pub struct SnowflakeProvider {
    #[serde(skip)]
    api_client: ApiClient,
    image_format: ImageFormat,
    #[serde(skip)]
    name: String,
}

impl SnowflakeProvider {
    pub fn new(
        host: String,
        token: String,
        tls_config: Option<TlsConfig>,
        request_builder: Option<RequestBuilderDecorator>,
    ) -> Result<Self> {
        // Hosts are often pasted from a browser or env file with a trailing slash or newline
        let mut host = host.trim().trim_end_matches('/').trim_end().to_lowercase();

        // Ensure host ends with snowflakecomputing.com
        if !host.ends_with("snowflakecomputing.com") {
            host = format!("{}.snowflakecomputing.com", host);
        }

        // Ensure host has https:// prefix
        let base_url = if !host.starts_with("https://") && !host.starts_with("http://") {
            format!("https://{}", host)
        } else {
            host
        };

        let parsed_url = url::Url::parse(&base_url)?;
        if parsed_url.scheme() != "https" {
            anyhow::bail!("Snowflake host must use HTTPS");
        }

        let auth = AuthMethod::BearerToken(token);
        let mut api_client =
            ApiClient::new_with_tls(base_url, auth, tls_config)?.with_https_only()?;
        if let Some(request_builder) = request_builder {
            api_client = api_client.with_request_builder(request_builder);
        }
        let api_client = api_client.with_header("User-Agent", "goose")?;

        Ok(Self {
            api_client,
            image_format: ImageFormat::OpenAi,
            name: SNOWFLAKE_PROVIDER_NAME.to_string(),
        })
    }

    async fn post(
        &self,
        model_config: &ModelConfig,
        payload: &Value,
    ) -> Result<Value, ProviderError> {
        let response = self
            .api_client
            .request("api/v2/cortex/inference:complete")
            .model_headers(model_config)?
            .streaming(true)
            .response_post(payload)
            .await?;

        let response = handle_status(response).await?;
        let headers = response.headers().clone();
        let is_json = headers
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.to_ascii_lowercase())
            .is_some_and(|v| v.contains("json"));
        let payload_text: String = if !is_json {
            response.text().await.ok().unwrap_or_default()
        } else {
            crate::http_status::read_error_body(response)
                .await
                .unwrap_or_default()
        };

        if let Ok(payload) = serde_json::from_str::<Value>(&payload_text) {
            if payload.get("code").is_some() {
                let code = payload
                    .get("code")
                    .and_then(|c| c.as_str())
                    .unwrap_or("Unknown code");
                let message = payload
                    .get("message")
                    .and_then(|m| m.as_str())
                    .unwrap_or("Unknown message");
                return Err(ProviderError::RequestFailed(format!(
                    "{} - {}",
                    code, message
                )));
            }
        }

        let lines = payload_text.lines().collect::<Vec<_>>();

        let mut text = String::new();
        let mut tool_name = String::new();
        let mut tool_input = String::new();
        let mut tool_use_id = String::new();
        for line in lines.iter() {
            if line.is_empty() {
                continue;
            }

            let json_str = match line.strip_prefix("data: ") {
                Some(s) => s,
                None => continue,
            };

            if let Ok(json_line) = serde_json::from_str::<Value>(json_str) {
                let choices = match json_line.get("choices").and_then(|c| c.as_array()) {
                    Some(choices) => choices,
                    None => {
                        continue;
                    }
                };

                let choice = match choices.first() {
                    Some(choice) => choice,
                    None => {
                        continue;
                    }
                };

                let delta = match choice.get("delta") {
                    Some(delta) => delta,
                    None => {
                        continue;
                    }
                };

                // Track if we found text in content_list to avoid duplication
                let mut found_text_in_content_list = false;

                // Handle content_list array first
                if let Some(content_list) = delta.get("content_list").and_then(|cl| cl.as_array()) {
                    for content_item in content_list {
                        match content_item.get("type").and_then(|t| t.as_str()) {
                            Some("text") => {
                                if let Some(text_content) =
                                    content_item.get("text").and_then(|t| t.as_str())
                                {
                                    text.push_str(text_content);
                                    found_text_in_content_list = true;
                                }
                            }
                            Some("tool_use") => {
                                if let Some(tool_id) =
                                    content_item.get("tool_use_id").and_then(|id| id.as_str())
                                {
                                    tool_use_id.push_str(tool_id);
                                }
                                if let Some(name) =
                                    content_item.get("name").and_then(|n| n.as_str())
                                {
                                    tool_name.push_str(name);
                                }
                                if let Some(input) =
                                    content_item.get("input").and_then(|i| i.as_str())
                                {
                                    tool_input.push_str(input);
                                }
                            }
                            _ => {
                                // Handle content items without explicit type but with tool information
                                if let Some(name) =
                                    content_item.get("name").and_then(|n| n.as_str())
                                {
                                    tool_name.push_str(name);
                                }
                                if let Some(tool_id) =
                                    content_item.get("tool_use_id").and_then(|id| id.as_str())
                                {
                                    tool_use_id.push_str(tool_id);
                                }
                                if let Some(input) =
                                    content_item.get("input").and_then(|i| i.as_str())
                                {
                                    tool_input.push_str(input);
                                }
                            }
                        }
                    }
                }

                // Handle direct content field (for text) only if we didn't find text in content_list
                if !found_text_in_content_list {
                    if let Some(content) = delta.get("content").and_then(|c| c.as_str()) {
                        text.push_str(content);
                    }
                }
            }
        }

        // Build the appropriate response structure
        let mut content_list = Vec::new();

        // Add text content if available
        if !text.is_empty() {
            content_list.push(json!({
                "type": "text",
                "text": text
            }));
        }

        // Add tool use content only if we have complete tool information
        if !tool_use_id.is_empty() && !tool_name.is_empty() {
            // Parse tool input as JSON if it's not empty
            let parsed_input = if tool_input.is_empty() {
                json!({})
            } else {
                serde_json::from_str::<Value>(&tool_input)
                    .unwrap_or_else(|_| json!({"raw_input": tool_input}))
            };

            content_list.push(json!({
                "type": "tool_use",
                "tool_use_id": tool_use_id,
                "name": tool_name,
                "input": parsed_input
            }));
        }

        // Ensure we always have at least some content
        if content_list.is_empty() {
            content_list.push(json!({
                "type": "text",
                "text": ""
            }));
        }

        let answer_payload = json!({
            "role": "assistant",
            "content": text,
            "content_list": content_list
        });

        Ok(answer_payload)
    }
}

impl crate::base::ProviderDescriptor for SnowflakeProvider {
    fn metadata() -> ProviderMetadata {
        ProviderMetadata::new(
            SNOWFLAKE_PROVIDER_NAME,
            "Snowflake",
            "Access the latest models using Snowflake Cortex services.",
            SNOWFLAKE_DOC_URL,
            vec![
                ConfigKey::new("SNOWFLAKE_HOST", true, false, None, true),
                ConfigKey::new("SNOWFLAKE_TOKEN", true, true, None, true),
            ],
        )
        .with_catalog_provider_id(SNOWFLAKE_CATALOG_PROVIDER_ID)
    }
}

#[async_trait]
impl Provider for SnowflakeProvider {
    fn catalog_provider_id(&self) -> &str {
        SNOWFLAKE_CATALOG_PROVIDER_ID
    }

    fn get_name(&self) -> &str {
        &self.name
    }

    async fn stream(
        &self,
        model_config: &ModelConfig,
        system: &str,
        messages: &[Message],
        tools: &[Tool],
    ) -> Result<MessageStream, ProviderError> {
        let payload = create_request(model_config, system, messages, tools)?;

        let mut log = start_log(model_config, &payload)?;

        let response = self
            .with_retry(|| async {
                let payload_clone = payload.clone();
                self.post(model_config, &payload_clone).await
            })
            .await?;

        let message = response_to_message(&response)?;
        let usage = get_usage(&response)?;
        let response_model = get_model(&response);

        log.write(&response, Some(&usage))?;

        let provider_usage = ProviderUsage::new(response_model, usage);
        Ok(crate::base::stream_from_single_message(
            message,
            provider_usage,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_provider(host: &str) -> Result<SnowflakeProvider> {
        SnowflakeProvider::new(host.to_string(), "token".to_string(), None, None)
    }

    #[test]
    fn rejects_http_host() {
        let error = create_provider("http://account.snowflakecomputing.com").unwrap_err();

        assert!(error.to_string().contains("HTTPS"));
    }

    #[test]
    fn accepts_https_host() {
        let provider = create_provider("https://account.snowflakecomputing.com").unwrap();

        assert_eq!(
            provider.api_client.host(),
            "https://account.snowflakecomputing.com"
        );
    }

    #[test]
    fn normalizes_schemeless_host_to_https() {
        let provider = create_provider("account").unwrap();

        assert_eq!(
            provider.api_client.host(),
            "https://account.snowflakecomputing.com"
        );
    }

    #[test]
    fn trims_trailing_slash_from_host() {
        let provider = create_provider("https://account.snowflakecomputing.com/").unwrap();

        assert_eq!(
            provider.api_client.host(),
            "https://account.snowflakecomputing.com"
        );
    }

    #[test]
    fn trims_surrounding_whitespace_from_host() {
        for host in [
            "account.snowflakecomputing.com\n",
            "  https://account.snowflakecomputing.com  ",
            "\taccount\r\n",
        ] {
            let provider = create_provider(host).unwrap();

            assert_eq!(
                provider.api_client.host(),
                "https://account.snowflakecomputing.com",
                "host: {host:?}"
            );
        }
    }

    #[test]
    fn normalizes_mixed_case_host_with_trailing_slash_and_whitespace() {
        for host in [
            "HTTPS://ACCOUNT.SNOWFLAKECOMPUTING.COM/",
            "ACCOUNT.snowflakecomputing.com/ \n",
            "account.snowflakecomputing.com//",
        ] {
            let provider = create_provider(host).unwrap();

            assert_eq!(
                provider.api_client.host(),
                "https://account.snowflakecomputing.com",
                "host: {host:?}"
            );
        }
    }
}
