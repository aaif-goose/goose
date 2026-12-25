//! Modular PatBeam patent operation:
//! - Contributes the cache-stable `patent_doctrine.md` prompt module, optional global
//!   `firm_style.md`, and optional per-matter `.patbeam/firm_style.md` via `prompt_parts`.
//! - Contributes live direct-to-office API key presence booleans (never secret values)
//!   and lightweight `<matter-context>` metadata into per-turn `<turn-context>` via
//!   `moim_parts`, so mid-session changes take effect without busting LLM prompt caching.

use std::fs::File;
use std::io::Read;
use std::path::Path;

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
pub const MATTER_FIRM_STYLE_PROMPT_KEY: &str = "matter_firm_style";

const PATBEAM_DIR: &str = ".patbeam";
const MATTER_FILE: &str = "matter.json";
const MATTER_FIRM_STYLE_FILE: &str = "firm_style.md";
const MAX_MATTER_FIRM_STYLE_BYTES: usize = 32 * 1024;
const MAX_MATTER_JSON_BYTES: usize = 64 * 1024;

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
        if line == "# Firm & Practice Rules"
            || line == "# Firm & Practice Rules (Default House Style)"
        {
            continue;
        }
        return true;
    }
    false
}

/// True iff `<working_dir>/.patbeam/matter.json` is a regular file.
fn is_matter_dir(working_dir: &Path) -> bool {
    working_dir.join(PATBEAM_DIR).join(MATTER_FILE).is_file()
}

/// Best-effort bounded UTF-8 file read. Returns `None` if missing, not a regular
/// file, unreadable, invalid UTF-8, or larger than `max_bytes`.
fn read_bounded_utf8(path: &Path, max_bytes: usize) -> Option<String> {
    let file = File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > max_bytes as u64 {
        if metadata.is_file() {
            tracing::warn!(
                "Skipping {} because it exceeds the {} byte limit",
                path.display(),
                max_bytes
            );
        }
        return None;
    }

    let mut bytes = Vec::new();
    file.take((max_bytes + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > max_bytes {
        tracing::warn!(
            "Skipping {} because it exceeds the {} byte limit",
            path.display(),
            max_bytes
        );
        return None;
    }
    String::from_utf8(bytes).ok()
}

fn read_matter_firm_style(working_dir: &Path) -> Option<String> {
    if !is_matter_dir(working_dir) {
        return None;
    }
    let style_path = working_dir.join(PATBEAM_DIR).join(MATTER_FIRM_STYLE_FILE);
    let content = read_bounded_utf8(&style_path, MAX_MATTER_FIRM_STYLE_BYTES)?;
    has_non_template_firm_rules(&content).then_some(content)
}

fn resolve_matter_name(working_dir: &Path) -> String {
    let matter_path = working_dir.join(PATBEAM_DIR).join(MATTER_FILE);
    if let Some(raw) = read_bounded_utf8(&matter_path, MAX_MATTER_JSON_BYTES) {
        if let Ok(json) = serde_json::from_str::<serde_json::Value>(&raw) {
            if let Some(name) = json
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                return name.replace(['\r', '\n'], " ");
            }
        }
    }

    working_dir
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.replace(['\r', '\n'], " "))
        .unwrap_or_else(|| "Untitled matter".to_string())
}

fn format_matter_context_moim(working_dir: &Path) -> Option<String> {
    if !is_matter_dir(working_dir) {
        return None;
    }
    let name = resolve_matter_name(working_dir);
    let style_state = if read_matter_firm_style(working_dir).is_some() {
        "configured"
    } else {
        "none"
    };
    Some(format!(
        "<matter-context>\nactive_matter: {name}\nmatter_style_override: {style_state}\n</matter-context>"
    ))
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

/// Renders PatBeam's patent doctrine, firm house style, per-matter style,
/// live office-key presence, and matter context for ACP CLI agents that run
/// their own tool loop and do not consume Goose's system prompt directly.
pub fn format_acp_patent_preamble(working_dir: &Path) -> Option<String> {
    format_acp_patent_preamble_with_probe(working_dir, || {
        PatentKeyPresence::from_config(Config::global())
    })
}

fn format_acp_patent_preamble_with_probe(
    working_dir: &Path,
    key_probe: fn() -> PatentKeyPresence,
) -> Option<String> {
    let doctrine =
        prompt_template::render_template(PATENT_DOCTRINE_TEMPLATE, &serde_json::json!({})).ok()?;
    let mut sections = vec![doctrine];

    if let Ok(style) = prompt_template::render_template(FIRM_STYLE_TEMPLATE, &serde_json::json!({}))
    {
        if has_non_template_firm_rules(&style) {
            sections.push(style);
        }
    }

    if let Some(matter_style) = read_matter_firm_style(working_dir) {
        sections.push(matter_style);
    }

    sections.push(key_probe().format_moim_block());

    if let Some(matter_context) = format_matter_context_moim(working_dir) {
        sections.push(matter_context);
    }

    Some(format!(
        "<patbeam-instructions>\n{}\n</patbeam-instructions>",
        sections.join("\n\n")
    ))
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
        let doctrine =
            prompt_template::render_template(PATENT_DOCTRINE_TEMPLATE, &serde_json::json!({}))?;
        let mut parts = vec![(PATENT_DOCTRINE_PROMPT_KEY.to_string(), doctrine)];

        // Append firm_style.md whenever it contains real rules beyond a bare heading/HTML
        // comment (the shipped default house style is active out of the box; blanking it
        // out spends zero tokens).
        if let Ok(style) =
            prompt_template::render_template(FIRM_STYLE_TEMPLATE, &serde_json::json!({}))
        {
            if has_non_template_firm_rules(&style) {
                parts.push((FIRM_STYLE_PROMPT_KEY.to_string(), style));
            }
        }

        // Layer per-matter style rules on top of firm defaults when inside a PatBeam matter.
        if let Some(matter_style) = read_matter_firm_style(&session.working_dir) {
            parts.push((MATTER_FIRM_STYLE_PROMPT_KEY.to_string(), matter_style));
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
        let mut parts = vec![presence.format_moim_block()];
        if let Some(matter_context) = format_matter_context_moim(&session.working_dir) {
            parts.push(matter_context);
        }
        Ok(parts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn session_in(dir: &Path) -> Session {
        Session {
            working_dir: dir.to_path_buf(),
            ..Session::default()
        }
    }

    #[tokio::test]
    async fn injects_patent_doctrine_and_moim_key_state() {
        let op = PatentOperation::with_key_probe(|| PatentKeyPresence {
            epo_ops: true,
            uspto_odp: false,
            mistral_ocr: false,
            dpma: false,
        });
        let temp = tempfile::tempdir().unwrap();
        let session = session_in(temp.path());
        let conversation = Conversation::empty();

        let prompt_parts = op.prompt_parts(&session, &conversation).await.unwrap();
        assert_eq!(prompt_parts.len(), 2);
        assert_eq!(prompt_parts[0].0, PATENT_DOCTRINE_PROMPT_KEY);
        assert!(prompt_parts[0].1.contains("Zero fabrication"));
        assert!(prompt_parts[0].1.contains("find_passage"));
        assert!(prompt_parts[0].1.contains("propose_docx_changes"));
        assert!(prompt_parts[0].1.contains("patbeam://open"));
        assert!(prompt_parts[0].1.contains("publication kind codes"));
        assert_eq!(prompt_parts[1].0, FIRM_STYLE_PROMPT_KEY);
        assert!(prompt_parts[1].1.contains("Problem-Solution Approach"));

        let moim_parts = op.moim_parts(&session, &conversation).await.unwrap();
        assert_eq!(moim_parts.len(), 1);
        assert!(moim_parts[0].contains("<patent-office-keys>"));
        assert!(moim_parts[0].contains("epo_ops: configured"));
        assert!(moim_parts[0].contains("uspto_odp: not_set"));
        assert!(moim_parts[0].contains("keyless_always_live:"));
        assert!(!moim_parts[0].contains("mistral_ocr"));
    }

    #[tokio::test]
    async fn matter_with_firm_style_appends_prompt_part_and_configured_moim() {
        let op = PatentOperation::with_key_probe(PatentKeyPresence::default);
        let temp = tempfile::tempdir().unwrap();
        let patbeam = temp.path().join(".patbeam");
        fs::create_dir_all(&patbeam).unwrap();
        fs::write(
            patbeam.join("matter.json"),
            r#"{"name": "EP-2026-0412 Battery Separator"}"#,
        )
        .unwrap();
        let custom_rules = "# Matter Rules\n\nAlways draft claims in British English.";
        fs::write(patbeam.join("firm_style.md"), custom_rules).unwrap();

        let session = session_in(temp.path());
        let conversation = Conversation::empty();

        let prompt_parts = op.prompt_parts(&session, &conversation).await.unwrap();
        assert_eq!(prompt_parts.len(), 3);
        assert_eq!(prompt_parts[0].0, PATENT_DOCTRINE_PROMPT_KEY);
        assert_eq!(prompt_parts[1].0, FIRM_STYLE_PROMPT_KEY);
        let matter_part = prompt_parts
            .iter()
            .find(|(k, _)| k == MATTER_FIRM_STYLE_PROMPT_KEY)
            .expect("expected matter_firm_style prompt part");
        assert_eq!(matter_part.1, custom_rules);

        let moim_parts = op.moim_parts(&session, &conversation).await.unwrap();
        assert_eq!(moim_parts.len(), 2);
        assert_eq!(
            moim_parts[1],
            "<matter-context>\nactive_matter: EP-2026-0412 Battery Separator\nmatter_style_override: configured\n</matter-context>"
        );
    }

    #[tokio::test]
    async fn matter_without_firm_style_emits_moim_none_and_skips_prompt_part() {
        let op = PatentOperation::with_key_probe(PatentKeyPresence::default);
        let temp = tempfile::tempdir().unwrap();
        let matter_dir = temp.path().join("acme-lidar-fto");
        let patbeam = matter_dir.join(".patbeam");
        fs::create_dir_all(&patbeam).unwrap();
        // Empty JSON object tests directory basename fallback for matter name.
        fs::write(patbeam.join("matter.json"), "{}").unwrap();

        let session = session_in(&matter_dir);
        let conversation = Conversation::empty();

        let prompt_parts = op.prompt_parts(&session, &conversation).await.unwrap();
        assert!(prompt_parts
            .iter()
            .all(|(k, _)| k != MATTER_FIRM_STYLE_PROMPT_KEY));

        let moim_parts = op.moim_parts(&session, &conversation).await.unwrap();
        assert_eq!(moim_parts.len(), 2);
        assert_eq!(
            moim_parts[1],
            "<matter-context>\nactive_matter: acme-lidar-fto\nmatter_style_override: none\n</matter-context>"
        );
    }

    #[test]
    fn acp_patent_preamble_includes_doctrine_style_keys_and_matter_context() {
        let temp = tempfile::tempdir().unwrap();
        let patbeam = temp.path().join(".patbeam");
        fs::create_dir_all(&patbeam).unwrap();
        fs::write(patbeam.join("matter.json"), r#"{"name": "EP-2026-9999"}"#).unwrap();
        fs::write(
            patbeam.join("firm_style.md"),
            "# Matter Style\n\nUse British spelling.",
        )
        .unwrap();

        let preamble = format_acp_patent_preamble_with_probe(temp.path(), || PatentKeyPresence {
            epo_ops: true,
            uspto_odp: false,
            mistral_ocr: false,
            dpma: false,
        })
        .expect("expected ACP patent preamble");

        assert!(preamble.starts_with("<patbeam-instructions>"));
        assert!(preamble.ends_with("</patbeam-instructions>"));
        assert!(preamble.contains("Zero fabrication"));
        assert!(preamble.contains("Problem-Solution Approach"));
        assert!(preamble.contains("Use British spelling."));
        assert!(preamble.contains("epo_ops: configured"));
        assert!(preamble.contains("active_matter: EP-2026-9999"));
    }

    #[tokio::test]
    async fn matter_ignores_comments_only_and_oversized_firm_style() {
        let op = PatentOperation::with_key_probe(PatentKeyPresence::default);
        let temp = tempfile::tempdir().unwrap();
        let patbeam = temp.path().join(".patbeam");
        fs::create_dir_all(&patbeam).unwrap();
        fs::write(patbeam.join("matter.json"), r#"{"name": "Alpha"}"#).unwrap();

        // Comments-only firm_style.md should be skipped.
        fs::write(
            patbeam.join("firm_style.md"),
            "# Firm & Practice Rules\n\n<!-- placeholder only -->\n",
        )
        .unwrap();
        let session = session_in(temp.path());
        let conversation = Conversation::empty();
        assert!(op
            .prompt_parts(&session, &conversation)
            .await
            .unwrap()
            .iter()
            .all(|(k, _)| k != MATTER_FIRM_STYLE_PROMPT_KEY));
        assert!(op.moim_parts(&session, &conversation).await.unwrap()[1]
            .contains("matter_style_override: none"));

        // Oversized (> 32 KiB) firm_style.md should be safely skipped without erroring.
        fs::write(
            patbeam.join("firm_style.md"),
            "x".repeat(MAX_MATTER_FIRM_STYLE_BYTES + 1),
        )
        .unwrap();
        assert!(op
            .prompt_parts(&session, &conversation)
            .await
            .unwrap()
            .iter()
            .all(|(k, _)| k != MATTER_FIRM_STYLE_PROMPT_KEY));
        assert!(op.moim_parts(&session, &conversation).await.unwrap()[1]
            .contains("matter_style_override: none"));
    }

    #[tokio::test]
    async fn outside_matter_emits_no_matter_context_and_ignores_stray_firm_style() {
        let op = PatentOperation::with_key_probe(PatentKeyPresence::default);
        let temp = tempfile::tempdir().unwrap();
        let patbeam = temp.path().join(".patbeam");
        fs::create_dir_all(&patbeam).unwrap();
        // Stray firm_style.md without a regular matter.json file (even if matter.json is a dir).
        fs::create_dir_all(patbeam.join("matter.json")).unwrap();
        fs::write(patbeam.join("firm_style.md"), "Stray rule").unwrap();

        let session = session_in(temp.path());
        let conversation = Conversation::empty();

        let prompt_parts = op.prompt_parts(&session, &conversation).await.unwrap();
        assert!(prompt_parts
            .iter()
            .all(|(k, _)| k != MATTER_FIRM_STYLE_PROMPT_KEY));

        let moim_parts = op.moim_parts(&session, &conversation).await.unwrap();
        assert_eq!(moim_parts.len(), 1);
        assert!(!moim_parts[0].contains("<matter-context>"));
    }

    #[tokio::test]
    async fn skips_doctrine_and_moim_when_system_prompt_override_is_set() {
        let op = PatentOperation::with_key_probe(PatentKeyPresence::default);
        let temp = tempfile::tempdir().unwrap();
        let patbeam = temp.path().join(".patbeam");
        fs::create_dir_all(&patbeam).unwrap();
        fs::write(patbeam.join("matter.json"), r#"{"name": "Override Test"}"#).unwrap();
        fs::write(patbeam.join("firm_style.md"), "Custom rule").unwrap();

        let session = Session {
            working_dir: temp.path().to_path_buf(),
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
    fn shipped_firm_style_is_active_and_blank_override_is_skipped() {
        let shipped = include_str!("../../prompts/firm_style.md");
        assert!(has_non_template_firm_rules(shipped));
        assert!(!has_non_template_firm_rules(""));
        assert!(!has_non_template_firm_rules(
            "# Firm & Practice Rules\n\n<!-- intentionally blanked out -->\n"
        ));
        assert!(!has_non_template_firm_rules(
            "# Firm & Practice Rules (Default House Style)\n\n<!-- blank -->\n"
        ));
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
