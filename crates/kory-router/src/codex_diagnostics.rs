use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

const MAX_PREVIEW_BYTES: usize = 16 * 1024;

#[derive(Default)]
pub struct Diagnostics {
    commands: HashMap<String, CommandPreview>,
    hook_notices: HashSet<(String, String)>,
}

#[derive(Default)]
struct CommandPreview {
    output: String,
    has_terminal: bool,
}

impl Diagnostics {
    pub(crate) fn begin_turn(&mut self) {
        self.commands.clear();
        self.hook_notices.clear();
    }

    pub(crate) fn first_notice(&mut self, notice: &Notice) -> bool {
        !notice.is_hook()
            || self
                .hook_notices
                .insert((notice.title.clone(), notice.detail.clone()))
    }

    pub(crate) fn failed_command_preview<'a>(
        &mut self,
        update: &'a Value,
    ) -> Option<(&'a str, String, bool)> {
        if !matches!(
            update.get("sessionUpdate").and_then(Value::as_str),
            Some("tool_call" | "tool_call_update")
        ) {
            return None;
        }
        let id = update.get("toolCallId").and_then(Value::as_str)?;
        let meta = &update["_meta"];
        if has_terminal_content(update, id) {
            self.commands.entry(id.into()).or_default().has_terminal = true;
        }
        if let Some(delta) = terminal_field(meta, "terminal_output_delta", id, "data")
            .or_else(|| terminal_field(meta, "terminal_output", id, "data"))
            .and_then(Value::as_str)
        {
            append_preview(
                &mut self.commands.entry(id.into()).or_default().output,
                delta,
            );
        }

        let status = update.get("status").and_then(Value::as_str);
        if !matches!(status, Some("completed" | "failed")) {
            return None;
        }
        let CommandPreview {
            output,
            has_terminal,
        } = self.commands.remove(id).unwrap_or_default();
        if status != Some("failed") {
            return None;
        }
        let exit_code = terminal_field(meta, "terminal_exit", id, "exit_code")
            .or_else(|| (!output.is_empty()).then(|| &update["rawOutput"]["exit_code"]))
            .and_then(Value::as_i64);
        let text = match (exit_code, output.trim().is_empty()) {
            (Some(code), false) => format!("Command exited with code {code}.\n\n{output}"),
            (Some(code), true) => format!("Command exited with code {code}."),
            (None, false) => output,
            (None, true) => return None,
        };
        Some((id, text, has_terminal))
    }

    // Codex streams terminal data in _meta. A plain ACP client needs
    // standard content on the failed result to display the diagnostic.
    pub(crate) fn failed_command_result(&mut self, update: &Value) -> Option<Value> {
        let (id, text, has_terminal) = self.failed_command_preview(update)?;
        if has_readable_content(update) {
            return None;
        }
        let content = json!({ "type": "content", "content": { "type": "text", "text": text } });
        let mut update = update.clone();
        let preserve_terminal = has_terminal && !has_terminal_content(&update, id);
        let mut blocks = update["content"].as_array().cloned().unwrap_or_default();
        if preserve_terminal {
            blocks.push(json!({ "type": "terminal", "terminalId": id }));
        }
        blocks.push(content);
        update["content"] = Value::Array(blocks);
        Some(update)
    }
}

fn terminal_field<'a>(meta: &'a Value, kind: &str, id: &str, field: &str) -> Option<&'a Value> {
    let terminal = meta.get(kind)?;
    if terminal.get("terminal_id")?.as_str()? != id {
        return None;
    }
    terminal.get(field)
}

fn append_preview(output: &mut String, text: &str) {
    const OMISSION: &str = "[Earlier output truncated]\n";
    if text.len() >= MAX_PREVIEW_BYTES {
        let start = text.ceil_char_boundary(text.len() - (MAX_PREVIEW_BYTES - OMISSION.len()));
        output.clear();
        output.push_str(OMISSION);
        output.push_str(&text[start..]);
        return;
    }
    output.push_str(text);
    if output.len() > MAX_PREVIEW_BYTES {
        let start = output.ceil_char_boundary(output.len() - (MAX_PREVIEW_BYTES - OMISSION.len()));
        output.replace_range(..start, OMISSION);
    }
}

fn has_readable_content(update: &Value) -> bool {
    update["content"].as_array().is_some_and(|blocks| {
        blocks.iter().any(|block| {
            block["content"]["text"]
                .as_str()
                .is_some_and(|text| !text.trim().is_empty())
        })
    })
}

fn has_terminal_content(update: &Value, id: &str) -> bool {
    update["content"].as_array().is_some_and(|blocks| {
        blocks
            .iter()
            .any(|block| block["type"] == "terminal" && block["terminalId"] == id)
    })
}

pub(crate) struct Notice {
    title: String,
    detail: String,
    severity: String,
}

impl Notice {
    pub(crate) fn from_update(update: &Value) -> Option<Self> {
        match update["sessionUpdate"].as_str()? {
            "notice" => Some(Self {
                title: update["title"].as_str()?.into(),
                detail: update["description"].as_str().unwrap_or_default().into(),
                severity: update["severity"].as_str()?.into(),
            }),
            // Older adapters use a single unlabelled message chunk. Model
            // messages in the same stream carry a messageId.
            "agent_message_chunk"
                if update.get("messageId").is_none() && update["content"]["type"] == "text" =>
            {
                let text = update["content"]["text"].as_str()?.strip_suffix("\n\n")?;
                let (title, detail) = text
                    .split_once(": ")
                    .or_else(|| text.strip_suffix('.').map(|title| (title, "")))?;
                is_hook_title(title).then(|| Self {
                    title: title.into(),
                    detail: detail.into(),
                    severity: "warning".into(),
                })
            }
            _ => None,
        }
    }

    pub(crate) fn text(&self) -> String {
        if self.detail.is_empty() {
            self.title.clone()
        } else {
            format!("{}: {}", self.title, self.detail)
        }
    }

    pub(crate) fn metadata(&self) -> Value {
        json!({
            "kind": if self.is_hook() { "hook" } else { "provider_notice" },
            "label": self.title,
            "headline": self.title,
            "severity": self.severity,
            "detail": self.detail,
        })
    }

    fn is_hook(&self) -> bool {
        self.severity == "warning" && is_hook_title(&self.title)
    }
}

fn is_hook_title(title: &str) -> bool {
    let Some((event, outcome)) = title.split_once(" hook ") else {
        return false;
    };
    let blocked = match event {
        "UserPromptSubmit" => "blocked the prompt",
        "PreToolUse" | "PermissionRequest" => "blocked the tool call",
        "PostToolUse" => "blocked the tool result",
        "PreModelRequest" => "blocked the model request",
        "PreCompact" => "blocked the compaction",
        "SubagentStart" => "blocked the subagent",
        "PostModelRequest" | "PostCompact" | "SessionStart" | "SessionEnd" | "SubagentStop"
        | "Stop" | "Interrupt" => "blocked the request",
        _ => return false,
    };
    outcome == blocked || outcome == "stopped the turn"
}
