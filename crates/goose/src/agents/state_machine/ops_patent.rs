//! Modular PatBeam patent operation:
//! - Contributes the cache-stable `patent_doctrine.md` prompt module via `prompt_parts`.
//! - Contributes live direct-to-office API key presence booleans (never secret values)
//!   into per-turn `<turn-context>` via `moim_parts`, so adding a key mid-session takes
//!   effect immediately without busting LLM prompt caching.

use anyhow::Result;
use async_trait::async_trait;

use crate::agents::state_machine::effects::GooseEffect;
use crate::agents::state_machine::Operation;
use crate::config::Config;
use crate::conversation::Conversation;
use crate::prompt_template;
use crate::session::Session;

pub const PATENT_DOCTRINE_PROMPT_KEY: &str = "patent_doctrine";
pub const PATENT_DOCTRINE_TEMPLATE: &str = "patent_doctrine.md";
pub const FIRM_STYLE_PROMPT_KEY: &str = "firm_style";
pub const FIRM_STYLE_TEMPLATE: &str = "firm_style.md";

fn has_non_template_firm_rules(rendered: &str) -> bool {
    let mut in_comment = false;
    for raw_line in rendered.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        if in_comment {
            if line.contains("-->") {
                in_comment = false;
            }
            continue;
        }
        if line.starts_with("<!--") {
            if !line.contains("-->") {
                in_comment = true;
            }
            continue;
        }
        if line == "# Firm & Practice Rules" {
            continue;
        }
        return true;
    }
    false
}

/// Boolean presence snapshot for direct-to-office patent API keys.
/// Carries presence flags only — never secret values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PatentKeyPresence {
    pub epo_ops: bool,
    pub uspto_odp: bool,
    pub mistral_ocr: bool,
    pub dpma: bool,
}

impl PatentKeyPresence {
    pub fn from_config(config: &Config) -> Self {
        let has = |key: &str| {
            config
                .get_secret::<String>(key)
                .ok()
                .is_some_and(|v| !v.trim().is_empty())
        };
        Self {
            epo_ops: has("EPO_CLIENT_ID") && has("EPO_CLIENT_SECRET"),
            uspto_odp: has("USPTO_ODP_API_KEY"),
            mistral_ocr: has("MISTRAL_API_KEY"),
            dpma: has("DPMA_CONNECT_PLUS_USERNAME") && has("DPMA_CONNECT_PLUS_PASSWORD"),
        }
    }

    pub fn format_moim_block(&self) -> String {
        let state = |configured: bool| if configured { "configured" } else { "not_set" };
        let mut lines = vec![
            "<patent-office-keys>".to_string(),
            format!("epo_ops: {}", state(self.epo_ops)),
            format!("uspto_odp: {}", state(self.uspto_odp)),
            "keyless_always_live: openalex_npl, academic_search, official_patent_law".to_string(),
        ];
        if self.mistral_ocr {
            lines.push("mistral_ocr: configured".to_string());
        }
        if self.dpma {
            lines.push("dpma_connect_plus: configured".to_string());
        }
        lines.push("</patent-office-keys>".to_string());
        lines.join("\n")
    }
}

pub struct PatentOperation {
    key_probe: fn() -> PatentKeyPresence,
}

impl Default for PatentOperation {
    fn default() -> Self {
        Self::new()
    }
}

impl PatentOperation {
    pub fn new() -> Self {
        Self {
            key_probe: || PatentKeyPresence::from_config(Config::global()),
        }
    }

    #[cfg(test)]
    fn with_key_probe(key_probe: fn() -> PatentKeyPresence) -> Self {
        Self { key_probe }
    }
}

#[async_trait]
impl Operation<Session, GooseEffect> for PatentOperation {
    fn name(&self) -> &'static str {
        "patent"
    }

    async fn prompt_parts(
        &self,
        session: &Session,
        _conversation: &Conversation,
    ) -> Result<Vec<(String, String)>> {
        if session.system_prompt_override.is_some() {
            return Ok(Vec::new());
        }
        let doctrine = prompt_template::render_template(
            PATENT_DOCTRINE_TEMPLATE,
            &serde_json::json!({}),
        )?;
        let mut parts = vec![(PATENT_DOCTRINE_PROMPT_KEY.to_string(), doctrine)];

        // Append firm_style.md only when the user/firm added real instructions beyond
        // the starter heading/HTML comment so empty defaults spend zero tokens.
        if let Ok(style) =
            prompt_template::render_template(FIRM_STYLE_TEMPLATE, &serde_json::json!({}))
        {
            if has_non_template_firm_rules(&style) {
                parts.push((FIRM_STYLE_PROMPT_KEY.to_string(), style));
            }
        }
        Ok(parts)
    }

    async fn moim_parts(
        &self,
        session: &Session,
        _conversation: &Conversation,
    ) -> Result<Vec<String>> {
        if session.system_prompt_override.is_some() {
            return Ok(Vec::new());
        }
        let presence = (self.key_probe)();
        Ok(vec![presence.format_moim_block()])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn injects_patent_doctrine_and_moim_key_state() {
        let op = PatentOperation::with_key_probe(|| PatentKeyPresence {
            epo_ops: true,
            uspto_odp: false,
            mistral_ocr: false,
            dpma: false,
        });
        let session = Session::default();
        let conversation = Conversation::empty();

        let prompt_parts = op.prompt_parts(&session, &conversation).await.unwrap();
        assert_eq!(prompt_parts.len(), 1);
        assert_eq!(prompt_parts[0].0, PATENT_DOCTRINE_PROMPT_KEY);
        assert!(prompt_parts[0].1.contains("Zero fabrication"));
        assert!(prompt_parts[0].1.contains("Preserve publication kind codes"));

        let moim_parts = op.moim_parts(&session, &conversation).await.unwrap();
        assert_eq!(moim_parts.len(), 1);
        assert!(moim_parts[0].contains("<patent-office-keys>"));
        assert!(moim_parts[0].contains("epo_ops: configured"));
        assert!(moim_parts[0].contains("uspto_odp: not_set"));
        assert!(moim_parts[0].contains("keyless_always_live:"));
        assert!(!moim_parts[0].contains("mistral_ocr"));
    }

    #[tokio::test]
    async fn skips_doctrine_and_moim_when_system_prompt_override_is_set() {
        let op = PatentOperation::with_key_probe(PatentKeyPresence::default);
        let session = Session {
            system_prompt_override: Some("Subagent override".to_string()),
            ..Session::default()
        };
        let conversation = Conversation::empty();

        assert!(op
            .prompt_parts(&session, &conversation)
            .await
            .unwrap()
            .is_empty());
        assert!(op
            .moim_parts(&session, &conversation)
            .await
            .unwrap()
            .is_empty());
    }

    #[test]
    fn skips_default_empty_firm_style_and_keeps_custom_rules() {
        let starter = include_str!("../../prompts/firm_style.md");
        assert!(!has_non_template_firm_rules(starter));
        assert!(has_non_template_firm_rules(
            "# Firm & Practice Rules\n\nDefault jurisdiction: EPO & DE. Write office-action drafts in German when requested."
        ));
    }

    #[test]
    fn key_presence_block_never_contains_secret_values() {
        let presence = PatentKeyPresence {
            epo_ops: true,
            uspto_odp: true,
            mistral_ocr: true,
            dpma: true,
        };
        let block = presence.format_moim_block();
        assert!(block.contains("epo_ops: configured"));
        assert!(block.contains("uspto_odp: configured"));
        assert!(block.contains("mistral_ocr: configured"));
        assert!(block.contains("dpma_connect_plus: configured"));
    }
}
