//! Engine-agnostic deferred tool calling through a fixed `call_tool` envelope.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::Result;
use async_trait::async_trait;
use oi_kit_agent::mcp::ExtensionOperation;
use oi_kit_providers::conversation::message::{Message, MessageContent, MessageContentBlock};
use rmcp::model::{
    CallToolRequestParams, CallToolResult, ContentBlock, ErrorCode, ErrorData, Role, Tool,
    ToolAnnotations,
};
use uuid::Uuid;

use super::ops_toolcalling::{
    extension_prompt_parts, pending_tool_requests, GooseExtensions, ToolDeferral, ToolDisposition,
};
use super::{applied, messages_since_kickoff, Emitter, GooseEffect, Operation, OperationResult};
use crate::agents::extension::ExtensionConfig;
use crate::agents::extension_manager::{get_tool_owner, recover_mangled_tool_name};
use crate::agents::reply_parts::is_tool_visible_to_model;
use crate::agents::tool_deferral::{
    deferred_mcp_tools, deferred_tool_names, eager_mcp_tools, visible_mcp_tools,
};
use crate::agents::tool_snapshot::ToolSnapshot;
use crate::agents::StateMachineServices;
use crate::conversation::Conversation;
use crate::session::Session;

const ENABLE_TOOLS: &str = "enable_tools";
const CALL_TOOL: &str = "call_tool";

#[derive(serde::Deserialize, schemars::JsonSchema)]
struct EnableToolsParams {
    /// Exact MCP tool names to load definitions for.
    tool_names: Vec<String>,
}

#[derive(schemars::JsonSchema)]
struct CallToolParams {
    /// Exact MCP tool name.
    #[allow(dead_code)]
    tool: String,
    /// The tool's arguments as a JSON object string; "{}" for none.
    #[allow(dead_code)]
    #[serde(default)]
    arguments_json: String,
}

#[derive(serde::Deserialize)]
struct CallToolArguments {
    tool: String,
    #[serde(default)]
    arguments_json: serde_json::Value,
}

fn enable_tools_tool() -> Result<Tool> {
    let schema: rmcp::model::JsonObject = serde_json::from_value(serde_json::to_value(
        schemars::schema_for!(EnableToolsParams),
    )?)?;
    Ok(Tool::new(
        ENABLE_TOOLS,
        "Load the argument schemas of MCP tools listed in the system instructions. It returns \
         their names, descriptions and parameter schemas in the tool result and does not run \
         them; run a tool only with call_tool using its exact name and a JSON object string of \
         its arguments.",
        schema,
    )
    .annotate(ToolAnnotations::new().read_only(true)))
}

fn call_tool_tool() -> Result<Tool> {
    let schema: rmcp::model::JsonObject =
        serde_json::from_value(serde_json::to_value(schemars::schema_for!(CallToolParams))?)?;
    Ok(Tool::new(
        CALL_TOOL,
        "Run an MCP tool by its exact name. This is the only way to run MCP tools: MCP tool \
         names are arguments to call_tool, never tools you can call directly. Put the tool's \
         arguments in `arguments_json` as a JSON object string (use \"{}\" when it takes none). \
         If you do not know the tool's argument schema, call enable_tools first and copy the \
         arguments from its parameters.",
        schema,
    ))
}

struct AvailableTools {
    snapshot: Arc<ToolSnapshot>,
    tools: Arc<Vec<Tool>>,
}

/// Fixed-tool wrapper deferral: the model sees only `enable_tools` and `call_tool`.
pub struct WrapperToolOperation {
    services: Arc<StateMachineServices>,
    tools: Arc<StdMutex<Option<Arc<ToolSnapshot>>>>,
    always_load_tools: HashSet<String>,
    available: StdMutex<Option<AvailableTools>>,
    extensions: ExtensionOperation<Session, ExtensionConfig>,
}

impl WrapperToolOperation {
    pub fn new(
        services: Arc<StateMachineServices>,
        tools: Arc<StdMutex<Option<Arc<ToolSnapshot>>>>,
        always_load_tools: Vec<String>,
    ) -> Self {
        let source = Arc::new(GooseExtensions::new(
            Arc::clone(&services),
            Arc::clone(&tools),
            Arc::new(ToolDeferral::new(false, Vec::new())),
        ));
        Self {
            services,
            tools,
            always_load_tools: always_load_tools.into_iter().collect(),
            available: StdMutex::new(None),
            extensions: ExtensionOperation::new(source),
        }
    }

    fn wrapper_active(snapshot: &ToolSnapshot) -> bool {
        #[cfg(feature = "code-mode")]
        if snapshot.is_enabled(crate::agents::platform_extensions::code_execution::EXTENSION_NAME) {
            return false;
        }
        let _ = snapshot;
        true
    }

    async fn snapshot(&self, session: &Session) -> Result<Arc<ToolSnapshot>> {
        ToolSnapshot::for_session(&self.tools, &self.services, &session.id).await
    }

    // Leaked marker text is only recovered on the assembled message: per chunk
    // the Markdown context may live in another chunk and a recovered request
    // would split text that Conversation::push cannot rejoin.
    async fn amend_message(
        &self,
        session: &Session,
        tools: &[Tool],
        message: &mut Message,
        recover_leaked: bool,
    ) -> Result<()> {
        let relevant = message.content.iter().any(|content| match content {
            MessageContent::ToolRequest(_) => true,
            MessageContent::Text(text) => {
                recover_leaked
                    && message.role == Role::Assistant
                    && text.text.contains("[TOOL_CALLS]")
            }
            _ => false,
        });
        if !relevant {
            return Ok(());
        }
        let snapshot = self.snapshot(session).await?;
        if !Self::wrapper_active(&snapshot) {
            return Ok(());
        }
        let available = self.available_tools(&snapshot).await;
        if recover_leaked {
            recover_leaked_tool_calls(message, tools, &available);
        }
        prepare_tool_requests(message, tools, &available);
        Ok(())
    }

    async fn available_tools(&self, snapshot: &Arc<ToolSnapshot>) -> Arc<Vec<Tool>> {
        if let Some(cached) = self.available.lock().unwrap().as_ref() {
            if Arc::ptr_eq(&cached.snapshot, snapshot) {
                return Arc::clone(&cached.tools);
            }
        }
        let tools = Arc::new(
            snapshot
                .tools()
                .await
                .into_iter()
                .filter(is_tool_visible_to_model)
                .collect::<Vec<_>>(),
        );
        *self.available.lock().unwrap() = Some(AvailableTools {
            snapshot: Arc::clone(snapshot),
            tools: Arc::clone(&tools),
        });
        tools
    }

    async fn enable_tools(
        &self,
        snapshot: &ToolSnapshot,
        call: &CallToolRequestParams,
    ) -> CallToolResult {
        let params = serde_json::from_value::<EnableToolsParams>(serde_json::Value::Object(
            call.arguments.clone().unwrap_or_default(),
        ));
        let params = match params {
            Ok(params) => params,
            Err(error) => {
                return CallToolResult::error(vec![ContentBlock::text(error.to_string())])
            }
        };
        let tools = visible_mcp_tools(snapshot).await;
        if let Some(name) = params
            .tool_names
            .iter()
            .find(|name| !tools.iter().any(|tool| tool.name == name.as_str()))
        {
            return CallToolResult::error(vec![ContentBlock::text(format!(
                "Unknown MCP tool: {name}"
            ))]);
        }
        let entries: Vec<_> = params
            .tool_names
            .iter()
            .filter_map(|name| {
                tools
                    .iter()
                    .find(|tool| tool.name == name.as_str())
                    .map(|tool| {
                        serde_json::json!({
                            "name": tool.name,
                            "description": tool.description,
                            "parameters": tool.input_schema,
                        })
                    })
            })
            .collect();
        CallToolResult::structured(serde_json::json!({
            "tools": entries,
            "note": "Run these only with call_tool: {\"tool\": \"<exact name>\", \"arguments_json\": \"<JSON object string>\"}. Never call the tool name directly. enable_tools returns definitions only and does not run a tool."
        }))
    }

    async fn answer_enable_tools(
        &self,
        session: &Session,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Result<Option<OperationResult<GooseEffect>>> {
        let messages = messages_since_kickoff(conversation)?;
        let requests: Vec<_> = pending_tool_requests(messages)
            .into_iter()
            .filter(|(request, disposition)| {
                *disposition == ToolDisposition::Execute
                    && request
                        .tool_call
                        .as_ref()
                        .is_ok_and(|call| call.name == ENABLE_TOOLS)
            })
            .collect();
        if requests.is_empty() {
            return Ok(None);
        }
        let snapshot = self.snapshot(session).await?;
        if !Self::wrapper_active(&snapshot) {
            return Ok(None);
        }
        let mut response = Message::user();
        for (request, _) in requests {
            let call = request
                .tool_call
                .as_ref()
                .expect("selected calls are parsed");
            let result = self.enable_tools(&snapshot, call).await;
            response.add_tool_response_with_metadata(
                request.id,
                Ok(result),
                request.metadata.as_ref(),
            );
        }
        let response = emit.message(response);
        Ok(Some(applied([response.into()])?))
    }
}

#[async_trait]
impl Operation<Session, GooseEffect> for WrapperToolOperation {
    fn name(&self) -> &'static str {
        "wrapper_tools"
    }

    async fn finalize_cancellation(
        &self,
        session: &Session,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Vec<GooseEffect> {
        <ExtensionOperation<Session, ExtensionConfig> as Operation<
            Session,
            GooseEffect,
        >>::finalize_cancellation(&self.extensions, session, conversation, emit)
        .await
    }

    async fn inference_tools(&self, session: &Session) -> Result<Vec<Tool>> {
        let snapshot = self.snapshot(session).await?;
        if !Self::wrapper_active(&snapshot) {
            return <ExtensionOperation<Session, ExtensionConfig> as Operation<
                Session,
                GooseEffect,
            >>::inference_tools(&self.extensions, session)
            .await;
        }
        let mut tools = eager_mcp_tools(&snapshot, &self.always_load_tools).await;
        tools.push(call_tool_tool()?);
        tools.push(enable_tools_tool()?);
        Ok(tools)
    }

    async fn execution_tools(&self, session: &Session) -> Result<Vec<Tool>> {
        let snapshot = self.snapshot(session).await?;
        if !Self::wrapper_active(&snapshot) {
            return Ok(Vec::new());
        }
        Ok(deferred_mcp_tools(&snapshot, &self.always_load_tools).await)
    }

    async fn prompt_parts(
        &self,
        session: &Session,
        conversation: &Conversation,
    ) -> Result<Vec<(String, String)>> {
        let snapshot = self.snapshot(session).await?;
        if !Self::wrapper_active(&snapshot) {
            return <ExtensionOperation<Session, ExtensionConfig> as Operation<
                Session,
                GooseEffect,
            >>::prompt_parts(&self.extensions, session, conversation)
            .await;
        }
        let mut extensions = snapshot.mcp.instructions().await;
        if extensions.is_empty() {
            return Ok(Vec::new());
        }
        // HashMap order shuffles across restarts and would bust the prompt cache.
        extensions.sort_by(|a, b| a.name.cmp(&b.name));
        let mut parts = extension_prompt_parts(&extensions, true);
        let mut names = deferred_tool_names(&snapshot, &self.always_load_tools).await;
        names.sort();
        parts.push((
            "mcp_tools".to_string(),
            format!(
                "MCP tools available through call_tool: {}. To run any of these MCP tools \
                 you must call the call_tool tool with the exact tool name and a JSON \
                 object string in arguments_json. Never call an MCP tool directly and \
                 never write a tool call as plain text. Call enable_tools with a tool name \
                 first when you need its argument schema.",
                names.join(", ")
            ),
        ));
        Ok(parts)
    }

    async fn run(
        &self,
        session: &Session,
        conversation: &Conversation,
        emit: &Emitter,
    ) -> Result<OperationResult<GooseEffect>> {
        if let Some(result) = self
            .answer_enable_tools(session, conversation, emit)
            .await?
        {
            return Ok(result);
        }
        <ExtensionOperation<Session, ExtensionConfig> as Operation<Session, GooseEffect>>::run(
            &self.extensions,
            session,
            conversation,
            emit,
        )
        .await
    }

    async fn amend_outgoing_messages(
        &self,
        session: &Session,
        _conversation: &Conversation,
        tools: &[Tool],
        messages: &mut Vec<Message>,
    ) -> Result<()> {
        let snapshot = self.snapshot(session).await?;
        if !Self::wrapper_active(&snapshot) {
            return Ok(());
        }
        let available = self.available_tools(&snapshot).await;
        *messages = rewrite_history_for_wrapper(messages, tools, &available);
        Ok(())
    }

    async fn amend_incoming_message(
        &self,
        session: &Session,
        _conversation: &Conversation,
        tools: &[Tool],
        message: &mut Message,
    ) -> Result<()> {
        self.amend_message(session, tools, message, false).await
    }

    async fn amend_assembled_message(
        &self,
        session: &Session,
        _conversation: &Conversation,
        tools: &[Tool],
        message: &mut Message,
    ) -> Result<()> {
        self.amend_message(session, tools, message, true).await
    }
}

fn parse_call_tool_arguments(
    raw: &serde_json::Map<String, serde_json::Value>,
) -> Result<(String, serde_json::Map<String, serde_json::Value>), String> {
    let params: CallToolArguments =
        serde_json::from_value(serde_json::Value::Object(raw.clone()))
        .map_err(|error| {
            format!(
                "call_tool expects {{\"tool\": \"<exact MCP tool name>\", \"arguments_json\": \"<JSON object string>\"}}: {error}"
            )
        })?;
    let tool = params.tool.trim().to_string();
    if tool.is_empty() {
        return Err("call_tool requires a non-empty `tool` name".to_string());
    }
    let raw_arguments = params.arguments_json;
    let arguments = match raw_arguments {
        serde_json::Value::Null => serde_json::Map::new(),
        serde_json::Value::Object(map) => map,
        serde_json::Value::String(raw) => {
            let raw = raw.trim();
            if raw.is_empty() {
                serde_json::Map::new()
            } else {
                match serde_json::from_str::<serde_json::Value>(raw) {
                    Ok(serde_json::Value::Object(map)) => map,
                    Ok(_) => {
                        return Err(
                            "call_tool `arguments_json` must be a JSON object string (for example \"{}\")"
                                .to_string(),
                        )
                    }
                    Err(error) => {
                        return Err(format!("call_tool `arguments_json` is not valid JSON: {error}"))
                    }
                }
            }
        }
        _ => {
            return Err(
                "call_tool `arguments_json` must be a JSON object or a JSON object string (for example \"{}\")"
                    .to_string(),
            )
        }
    };
    Ok((tool, arguments))
}

fn resolve_call_tool(
    request: &mut CallToolRequestParams,
    available_tools: &[Tool],
) -> Result<(), String> {
    let raw = request.arguments.clone().unwrap_or_default();
    let (name, arguments) = parse_call_tool_arguments(&raw)?;
    let available: Vec<_> = available_tools
        .iter()
        .filter(|tool| tool.name.as_ref() != CALL_TOOL && tool.name.as_ref() != ENABLE_TOOLS)
        .cloned()
        .collect();
    let resolved = available
        .iter()
        .find(|tool| tool.name.as_ref() == name)
        .map(|tool| tool.name.to_string())
        .or_else(|| {
            let owners: Vec<_> = available
                .iter()
                .map(|tool| (tool.name.as_ref(), get_tool_owner(tool)))
                .collect();
            recover_mangled_tool_name(
                &name,
                owners.iter().map(|(name, owner)| (*name, owner.as_deref())),
            )
        })
        .ok_or_else(|| format!("Unknown MCP tool in call_tool: {name}"))?;
    request.name = resolved.into();
    request.arguments = Some(arguments);
    Ok(())
}

/// Replays historical MCP calls as `call_tool` envelopes and strips leaked tool-call text.
fn rewrite_history_for_wrapper(
    messages: &[Message],
    advertised_tools: &[Tool],
    available_tools: &[Tool],
) -> Vec<Message> {
    let advertised: HashSet<&str> = advertised_tools
        .iter()
        .map(|tool| tool.name.as_ref())
        .collect();
    let mut rewritten = Vec::with_capacity(messages.len());
    for message in messages {
        let mut message = message.clone();
        let mut stripped_leaked_text = false;
        let assistant = message.role == rmcp::model::Role::Assistant;
        for content in &mut message.content {
            match content {
                MessageContent::ToolRequest(request) => {
                    let Ok(call) = &mut request.tool_call else {
                        continue;
                    };
                    if advertised.contains(call.name.as_ref()) {
                        continue;
                    }
                    let arguments =
                        serde_json::Value::Object(call.arguments.clone().unwrap_or_default());
                    let arguments_json =
                        serde_json::to_string(&arguments).unwrap_or_else(|_| "{}".to_string());
                    let mut wrapper_arguments = serde_json::Map::new();
                    wrapper_arguments.insert(
                        "tool".to_string(),
                        serde_json::Value::String(call.name.to_string()),
                    );
                    wrapper_arguments.insert(
                        "arguments_json".to_string(),
                        serde_json::Value::String(arguments_json),
                    );
                    call.name = CALL_TOOL.into();
                    call.arguments = Some(wrapper_arguments);
                }
                MessageContent::Text(text) if assistant && text.text.contains("[TOOL_CALLS]") => {
                    let (remainder, calls) =
                        parse_leaked_tool_calls(&text.text, advertised_tools, available_tools);
                    if !calls.is_empty() {
                        text.text = remainder;
                        stripped_leaked_text = true;
                    }
                }
                _ => {}
            }
        }
        if stripped_leaked_text {
            message.content.retain(|content| match content {
                MessageContent::Text(text) => !text.text.trim().is_empty(),
                _ => true,
            });
            let has_content = message.content.iter().any(|content| match content {
                MessageContent::Thinking(_) | MessageContent::RedactedThinking(_) => false,
                MessageContent::Text(text) => !text.text.trim().is_empty(),
                _ => true,
            });
            if !has_content {
                continue;
            }
        }
        rewritten.push(message);
    }
    rewritten
}

/// Markdown code spans hold quoted examples rather than live tool calls.
fn code_spans(text: &str) -> Vec<Range<usize>> {
    let mut spans: Vec<Range<usize>> = Vec::new();
    let mut fence: Option<(usize, u8, usize)> = None;
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        let line_start = offset;
        offset += line.len();
        let trimmed = line.trim_start_matches(' ');
        let indent = line.len() - trimmed.len();
        let bytes = trimmed.as_bytes();
        let marker = bytes
            .first()
            .copied()
            .filter(|byte| matches!(byte, b'`' | b'~'));
        let run = marker.map_or(0, |byte| bytes.iter().take_while(|b| **b == byte).count());
        let rest = trimmed.get(run..).unwrap_or_default();
        if let Some((start, ch, len)) = fence {
            if indent <= 3 && marker == Some(ch) && run >= len && rest.trim().is_empty() {
                spans.push(start..offset);
                fence = None;
            }
        } else if let Some(ch) = marker {
            if indent <= 3 && run >= 3 && !rest.contains(char::from(ch)) {
                fence = Some((line_start, ch, run));
            }
        }
    }
    if let Some((start, _, _)) = fence {
        spans.push(start..text.len());
    }
    let mut inline = Vec::new();
    let mut cursor = 0usize;
    for span in &spans {
        inline_code_spans(text, cursor, span.start, &mut inline);
        cursor = span.end;
    }
    inline_code_spans(text, cursor, text.len(), &mut inline);
    spans.extend(inline);
    spans.sort_by_key(|span| span.start);
    spans
}

fn inline_code_spans(text: &str, start: usize, end: usize, spans: &mut Vec<Range<usize>>) {
    let bytes = text.as_bytes();
    let mut index = start;
    while index < end {
        if bytes[index] != b'`' {
            index += 1;
            continue;
        }
        let open = index;
        while index < end && bytes[index] == b'`' {
            index += 1;
        }
        let ticks = index - open;
        let mut probe = index;
        let mut close = None;
        while probe < end {
            if bytes[probe] == b'`' {
                let close_open = probe;
                while probe < end && bytes[probe] == b'`' {
                    probe += 1;
                }
                if probe - close_open == ticks {
                    close = Some(probe);
                    break;
                }
            } else if bytes[probe] == b'\n' {
                let next = probe + 1;
                let line = text.get(next..end).unwrap_or_default();
                let line_end = line.find('\n').map_or(end, |position| next + position);
                let segment = text.get(next..line_end).unwrap_or_default();
                if segment.trim().is_empty() {
                    break;
                }
                probe += 1;
            } else {
                probe += 1;
            }
        }
        if let Some(close_end) = close {
            spans.push(open..close_end);
            index = close_end;
        }
    }
}

/// Replaces protocol frame regions (`[TOOL_CALLS]name[ARGS]{json}[/TOOL_CALLS]`) with
/// spaces, preserving byte offsets and newlines. Markdown quote detection runs on the
/// masked text so backticks inside JSON arguments cannot pair across frames and cause a
/// later marker to be misclassified as quoted.
fn mask_protocol_frames(text: &str) -> String {
    const MARKER: &str = "[TOOL_CALLS]";
    const ARGS: &str = "[ARGS]";
    let mut masked: Vec<u8> = text.as_bytes().to_vec();
    let mut cursor = 0usize;
    while let Some(found) = text.get(cursor..).and_then(|rest| rest.find(MARKER)) {
        let position = cursor + found;
        let Some(after_marker) = text.get(position + MARKER.len()..) else {
            break;
        };
        let Some(args_offset) = after_marker.find(ARGS) else {
            break;
        };
        let json_start = position + MARKER.len() + args_offset + ARGS.len();
        let Some(json_slice) = text.get(json_start..) else {
            break;
        };
        let mut stream =
            serde_json::Deserializer::from_str(json_slice).into_iter::<serde_json::Value>();
        match stream.next() {
            Some(Ok(_)) => {
                let mut frame_end = json_start + stream.byte_offset();
                if text
                    .get(frame_end..)
                    .is_some_and(|rest| rest.starts_with("[/TOOL_CALLS]"))
                {
                    frame_end += "[/TOOL_CALLS]".len();
                }
                for byte in &mut masked[position..frame_end] {
                    if *byte != b'\n' {
                        *byte = b' ';
                    }
                }
                cursor = frame_end;
            }
            _ => break,
        }
    }
    String::from_utf8(masked).unwrap_or_else(|_| text.to_string())
}

/// Turns leaked `[TOOL_CALLS]name[ARGS]{json}` text into tool requests.
fn parse_leaked_tool_calls(
    text: &str,
    advertised_tools: &[Tool],
    available_tools: &[Tool],
) -> (String, Vec<MessageContentBlock>) {
    const MARKER: &str = "[TOOL_CALLS]";
    let masked = mask_protocol_frames(text);
    let code = code_spans(&masked);
    let mut remainder = String::new();
    let mut calls = Vec::new();
    let mut cursor = 0usize;
    loop {
        let Some(found) = text.get(cursor..).and_then(|rest| rest.find(MARKER)) else {
            remainder.push_str(text.get(cursor..).unwrap_or_default());
            break;
        };
        let position = cursor + found;
        let line_start = masked
            .get(..position)
            .and_then(|before| before.rfind('\n'))
            .map_or(0, |index| index + 1);
        let line_prefix = masked.get(line_start..position).unwrap_or_default();
        let quoted = code.iter().any(|span| span.contains(&position))
            || line_prefix.trim_start().starts_with('>');
        if quoted {
            remainder.push_str(
                text.get(cursor..position + MARKER.len())
                    .unwrap_or_default(),
            );
            cursor = position + MARKER.len();
            continue;
        }
        remainder.push_str(text.get(cursor..position).unwrap_or_default());
        let after_marker = text.get(position + MARKER.len()..).unwrap_or_default();
        let Some((name, json_slice)) = after_marker.split_once("[ARGS]") else {
            remainder.push_str(text.get(position..).unwrap_or_default());
            break;
        };
        let name = name.trim();
        let mut stream =
            serde_json::Deserializer::from_str(json_slice).into_iter::<serde_json::Value>();
        let Some(Ok(serde_json::Value::Object(arguments))) = stream.next() else {
            remainder.push_str(text.get(position..).unwrap_or_default());
            break;
        };
        let json_start = position + MARKER.len() + (after_marker.len() - json_slice.len());
        let hidden_mcp_tool = available_tools
            .iter()
            .any(|tool| tool.name.as_ref() == name)
            && !advertised_tools
                .iter()
                .any(|tool| tool.name.as_ref() == name);
        let known = name == CALL_TOOL
            || hidden_mcp_tool
            || advertised_tools
                .iter()
                .any(|tool| tool.name.as_ref() == name);
        if !known {
            remainder.push_str(text.get(position..).unwrap_or_default());
            break;
        }
        let request = if hidden_mcp_tool {
            let arguments_json = serde_json::to_string(&serde_json::Value::Object(arguments))
                .unwrap_or_else(|_| "{}".to_string());
            let mut wrapper_arguments = serde_json::Map::new();
            wrapper_arguments.insert(
                "tool".to_string(),
                serde_json::Value::String(name.to_string()),
            );
            wrapper_arguments.insert(
                "arguments_json".to_string(),
                serde_json::Value::String(arguments_json),
            );
            CallToolRequestParams::new(CALL_TOOL).with_arguments(wrapper_arguments)
        } else {
            CallToolRequestParams::new(name.to_string()).with_arguments(arguments)
        };
        let id = format!("call_leaked_{}", Uuid::new_v4());
        calls.push(MessageContentBlock::tool_request(id, Ok(request)));
        let mut next = json_start + stream.byte_offset();
        if text
            .get(next..)
            .is_some_and(|rest| rest.starts_with("[/TOOL_CALLS]"))
        {
            next += "[/TOOL_CALLS]".len();
        }
        cursor = next;
    }
    (remainder, calls)
}

fn coalesce_adjacent_text(content: Vec<MessageContentBlock>) -> Vec<MessageContentBlock> {
    let mut merged: Vec<MessageContentBlock> = Vec::with_capacity(content.len());
    for block in content {
        match (merged.last_mut(), block) {
            (Some(MessageContentBlock::Text(last)), MessageContentBlock::Text(new))
                if last.meta == new.meta && last.annotations == new.annotations =>
            {
                last.text.push_str(&new.text);
            }
            (_, block) => merged.push(block),
        }
    }
    merged
}

fn recover_leaked_tool_calls(
    message: &mut Message,
    advertised_tools: &[Tool],
    available_tools: &[Tool],
) {
    if message.role != rmcp::model::Role::Assistant
        || available_tools.is_empty()
        || !message
            .content
            .iter()
            .any(|content| matches!(content, MessageContent::Text(text) if text.text.contains("[TOOL_CALLS]")))
    {
        return;
    }
    let content = coalesce_adjacent_text(std::mem::take(&mut message.content));
    let mut rebuilt = Vec::with_capacity(content.len());
    for content in content {
        match content {
            MessageContent::Text(text) if text.text.contains("[TOOL_CALLS]") => {
                let (remainder, calls) =
                    parse_leaked_tool_calls(&text.text, advertised_tools, available_tools);
                if calls.is_empty() {
                    rebuilt.push(MessageContent::Text(text));
                } else {
                    if !remainder.trim().is_empty() {
                        rebuilt.push(MessageContent::text(remainder));
                    }
                    rebuilt.extend(calls);
                }
            }
            other => rebuilt.push(other),
        }
    }
    message.content = rebuilt;
}

fn prepare_tool_requests(
    message: &mut Message,
    advertised_tools: &[Tool],
    available_tools: &[Tool],
) {
    let tool_owners = advertised_tools
        .iter()
        .map(|tool| (tool.name.as_ref(), get_tool_owner(tool)))
        .collect::<Vec<_>>();
    let available_owners = available_tools
        .iter()
        .map(|tool| (tool.name.as_ref(), get_tool_owner(tool)))
        .collect::<Vec<_>>();

    for content in &mut message.content {
        let MessageContent::ToolRequest(request) = content else {
            continue;
        };
        let Ok(tool_call) = &mut request.tool_call else {
            continue;
        };

        if tool_call.name.as_ref() == CALL_TOOL {
            if let Err(error) = resolve_call_tool(tool_call, available_tools) {
                request.tool_call = Err(ErrorData::new(ErrorCode::INVALID_PARAMS, error, None));
                continue;
            }
        }

        if !advertised_tools
            .iter()
            .any(|tool| tool.name == tool_call.name)
        {
            if let Some(recovered) = recover_mangled_tool_name(
                &tool_call.name,
                tool_owners
                    .iter()
                    .map(|(name, owner)| (*name, owner.as_deref())),
            ) {
                tool_call.name = recovered.into();
            } else if !available_tools
                .iter()
                .any(|tool| tool.name == tool_call.name)
            {
                if let Some(recovered) = recover_mangled_tool_name(
                    &tool_call.name,
                    available_owners
                        .iter()
                        .map(|(name, owner)| (*name, owner.as_deref())),
                ) {
                    tool_call.name = recovered.into();
                }
            }
        }

        let Some(tool) = advertised_tools
            .iter()
            .find(|tool| tool.name == tool_call.name)
            .or_else(|| {
                available_tools
                    .iter()
                    .find(|tool| tool.name == tool_call.name)
            })
        else {
            continue;
        };
        let schema = serde_json::Value::Object(tool.input_schema.as_ref().clone());
        tool_call.arguments =
            crate::agents::reply_parts::coerce_tool_arguments(tool_call.arguments.clone(), &schema);

        let Some(meta) = &tool.meta else {
            continue;
        };
        let Ok(serde_json::Value::Object(meta)) = serde_json::to_value(meta) else {
            continue;
        };
        match request.tool_meta.as_mut() {
            Some(serde_json::Value::Object(existing)) => {
                for (key, value) in meta {
                    existing.entry(key).or_insert(value);
                }
            }
            None => request.tool_meta = Some(serde_json::Value::Object(meta)),
            Some(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::conversation::message::ToolRequest;
    use rmcp::object;

    fn request(name: &str) -> Message {
        Message::assistant()
            .with_tool_request("request", Ok(CallToolRequestParams::new(name.to_string())))
    }

    fn tool_request(message: &Message) -> &ToolRequest {
        message.content[0].as_tool_request().unwrap()
    }

    fn tool_name(message: &Message) -> &str {
        tool_request(message)
            .tool_call
            .as_ref()
            .unwrap()
            .name
            .as_ref()
    }

    #[test]
    fn call_tool_resolves_the_real_tool_and_coerces_arguments() {
        let advertised = vec![Tool::new(
            CALL_TOOL,
            "run a tool",
            object!({
                "type": "object",
                "properties": {
                    "tool": { "type": "string" },
                    "arguments_json": { "type": "string" }
                }
            }),
        )];
        let available = vec![Tool::new(
            "calculator__add",
            "add a value",
            object!({
                "type": "object",
                "properties": { "value": { "type": "integer" } }
            }),
        )];
        let mut message = Message::assistant().with_tool_request(
            "request",
            Ok(
                CallToolRequestParams::new("call_tool").with_arguments(object!({
                    "tool": "calculator__add",
                    "arguments_json": "{\"value\":\"4\"}"
                })),
            ),
        );

        prepare_tool_requests(&mut message, &advertised, &available);

        let call = tool_request(&message)
            .tool_call
            .as_ref()
            .expect("rewritten call");
        assert_eq!(call.name.as_ref(), "calculator__add");
        assert_eq!(call.arguments.as_ref().unwrap()["value"], 4);
    }

    #[test]
    fn call_tool_rejects_an_unknown_tool_name() {
        let advertised = vec![Tool::new(
            CALL_TOOL,
            "run a tool",
            object!({"type": "object"}),
        )];
        let available = vec![Tool::new(
            "calculator__add",
            "add a value",
            object!({"type": "object"}),
        )];
        let mut message = Message::assistant().with_tool_request(
            "request",
            Ok(
                CallToolRequestParams::new("call_tool").with_arguments(object!({
                    "tool": "calculator__missing",
                    "arguments_json": "{}"
                })),
            ),
        );

        prepare_tool_requests(&mut message, &advertised, &available);

        assert!(tool_request(&message).tool_call.is_err());
    }

    #[test]
    fn call_tool_accepts_arguments_as_an_object_too() {
        let advertised = vec![Tool::new(
            CALL_TOOL,
            "run a tool",
            object!({"type": "object"}),
        )];
        let available = vec![Tool::new(
            "calculator__add",
            "add a value",
            object!({
                "type": "object",
                "properties": { "value": { "type": "integer" } }
            }),
        )];
        let mut message = Message::assistant().with_tool_request(
            "request",
            Ok(
                CallToolRequestParams::new("call_tool").with_arguments(object!({
                    "tool": "calculator__add",
                    "arguments_json": { "value": 4 }
                })),
            ),
        );

        prepare_tool_requests(&mut message, &advertised, &available);

        let call = tool_request(&message)
            .tool_call
            .as_ref()
            .expect("rewritten call");
        assert_eq!(call.name.as_ref(), "calculator__add");
        assert_eq!(call.arguments.as_ref().unwrap()["value"], 4);
    }

    #[test]
    fn history_replays_direct_calls_as_call_tool() {
        let advertised = vec![
            Tool::new(CALL_TOOL, "run a tool", object!({"type": "object"})),
            Tool::new(
                ENABLE_TOOLS,
                "load definitions",
                object!({"type": "object"}),
            ),
        ];
        let available = vec![Tool::new(
            "nextcloud__nc_calendar_update_todo",
            "update a todo",
            object!({
                "type": "object",
                "properties": { "calendar_name": { "type": "string" } }
            }),
        )];
        let direct = Message::assistant().with_tool_request(
            "request",
            Ok(
                CallToolRequestParams::new("nextcloud__nc_calendar_update_todo")
                    .with_arguments(object!({"calendar_name": "watch-list"})),
            ),
        );
        let advertised_call = Message::assistant().with_tool_request(
            "enable",
            Ok(CallToolRequestParams::new(ENABLE_TOOLS)
                .with_arguments(object!({"tool_names": ["nextcloud__nc_calendar_update_todo"]}))),
        );

        let rewritten =
            rewrite_history_for_wrapper(&[direct, advertised_call], &advertised, &available);

        assert_eq!(rewritten.len(), 2);
        let call = tool_request(&rewritten[0])
            .tool_call
            .as_ref()
            .expect("valid call");
        assert_eq!(call.name.as_ref(), CALL_TOOL);
        let arguments = call.arguments.as_ref().unwrap();
        assert_eq!(arguments["tool"], "nextcloud__nc_calendar_update_todo");
        let arguments_json: serde_json::Value =
            serde_json::from_str(arguments["arguments_json"].as_str().unwrap()).unwrap();
        assert_eq!(arguments_json["calendar_name"], "watch-list");
        assert_eq!(
            tool_name(&rewritten[1]),
            ENABLE_TOOLS,
            "advertised wrapper calls keep their names"
        );
    }

    #[test]
    fn history_strips_leaked_tool_call_text() {
        let advertised = vec![Tool::new(
            CALL_TOOL,
            "run a tool",
            object!({"type": "object"}),
        )];
        let available = vec![Tool::new(
            "nextcloud__nc_calendar_update_todo",
            "update a todo",
            object!({"type": "object"}),
        )];
        let with_prose = Message::assistant().with_text(
            "I'll update it.\n[TOOL_CALLS]nextcloud__nc_calendar_update_todo[ARGS]{\"calendar_name\":\"watch-list\"}",
        );
        let only_leak = Message::assistant().with_text(
            "[TOOL_CALLS]nextcloud__nc_calendar_update_todo[ARGS]{\"calendar_name\":\"watch-list\"}",
        );
        let user_text = "[TOOL_CALLS]nextcloud__nc_calendar_update_todo[ARGS]{}";
        let user = Message::user().with_text(user_text);

        let rewritten =
            rewrite_history_for_wrapper(&[with_prose, only_leak, user], &advertised, &available);

        assert_eq!(rewritten.len(), 2);
        assert_eq!(rewritten[0].as_concat_text().trim(), "I'll update it.");
        assert!(!rewritten[0].as_concat_text().contains("[TOOL_CALLS]"));
        assert_eq!(
            rewritten[1].as_concat_text(),
            user_text,
            "user text must never be sanitized"
        );
    }

    #[test]
    fn leaked_mistral_tool_call_text_is_recovered_and_resolved() {
        let advertised = vec![Tool::new(
            CALL_TOOL,
            "run a tool",
            object!({"type": "object"}),
        )];
        let available = vec![Tool::new(
            "nextcloud__nc_calendar_update_todo",
            "update a todo",
            object!({
                "type": "object",
                "properties": { "calendar_name": { "type": "string" } }
            }),
        )];
        let mut message = Message::assistant().with_text(
            "Updating now.\n[TOOL_CALLS]nextcloud__nc_calendar_update_todo[ARGS]{\"calendar_name\":\"watch-list\"}[/TOOL_CALLS]\nAll set.",
        );

        recover_leaked_tool_calls(&mut message, &advertised, &available);
        prepare_tool_requests(&mut message, &advertised, &available);

        assert!(message
            .content
            .iter()
            .any(|content| matches!(content, MessageContent::ToolRequest(_))));
        assert_eq!(
            message
                .content
                .iter()
                .filter_map(|content| match content {
                    MessageContent::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect::<String>()
                .trim(),
            "Updating now.\n\nAll set."
        );
        assert!(!message.as_concat_text().contains("[TOOL_CALLS]"));

        let call = message
            .content
            .iter()
            .find_map(|content| content.as_tool_request())
            .and_then(|request| request.tool_call.as_ref().ok())
            .expect("recovered call");
        assert_eq!(call.name.as_ref(), "nextcloud__nc_calendar_update_todo");
        assert_eq!(
            call.arguments.as_ref().unwrap()["calendar_name"],
            "watch-list"
        );
    }

    #[test]
    fn code_spans_cover_fences_and_inline_runs() {
        let text = "a\n```rust\ncode\n```\nb `inline` c\n~~~\nunclosed tilde";
        let spans = code_spans(text);
        assert_eq!(spans.len(), 3);
        assert_eq!(text.get(spans[0].clone()), Some("```rust\ncode\n```\n"));
        assert_eq!(text.get(spans[1].clone()), Some("`inline`"));
        assert_eq!(text.get(spans[2].clone()), Some("~~~\nunclosed tilde"));
    }

    #[test]
    fn leaked_text_with_unknown_tool_stays_text() {
        let advertised = vec![Tool::new(
            CALL_TOOL,
            "run a tool",
            object!({"type": "object"}),
        )];
        let available = vec![Tool::new(
            "calculator__add",
            "add a value",
            object!({"type": "object"}),
        )];
        let original = "[TOOL_CALLS]calculator__missing[ARGS]{\"value\":1}";
        let mut message = Message::assistant().with_text(original);

        recover_leaked_tool_calls(&mut message, &advertised, &available);

        assert_eq!(message.as_concat_text(), original);
        assert!(!message
            .content
            .iter()
            .any(|content| matches!(content, MessageContent::ToolRequest(_))));
    }

    #[test]
    fn direct_request_is_not_rewritten_when_advertised() {
        let advertised = vec![Tool::new(
            "calculator__add",
            "add",
            object!({"type": "object"}),
        )];
        let mut message = request("calculator__add");

        prepare_tool_requests(&mut message, &advertised, &[]);

        assert_eq!(tool_name(&message), "calculator__add");
    }
}
