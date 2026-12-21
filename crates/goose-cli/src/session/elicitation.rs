mod terminal;

use super::output::sanitize_prompt_line;
use console::{style, Term};
use goose::action_required_manager::PendingElicitation;
use rmcp::model::ElicitationAction;
use serde_json::Value;
use std::collections::HashMap;
use std::io::BufRead;
use std::io::{self, IsTerminal};
use tokio_util::sync::CancellationToken;

#[cfg(all(test, unix))]
#[path = "../../tests/support/elicitation_signals.rs"]
mod signal_tests;

#[cfg(all(test, windows))]
#[path = "../../tests/support/elicitation_windows.rs"]
mod windows_tests;

pub struct ElicitationInput {
    pub action: ElicitationAction,
    pub user_data: HashMap<String, Value>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum SelectChoice {
    Value(String),
    Skip,
}

struct SingleSelect<'a> {
    field_name: &'a str,
    description: Option<&'a str>,
    options: Vec<(SelectChoice, String)>,
    initial_value: Option<SelectChoice>,
}

pub async fn collect_pending_input(
    pending: &PendingElicitation,
    message: String,
    schema: Value,
    turn_cancel: &CancellationToken,
    has_prompted_elicitation: &mut bool,
) -> anyhow::Result<Option<ElicitationInput>> {
    let require_fresh_input = *has_prompted_elicitation;
    let input_cancel = turn_cancel.child_token();
    let _cancel_on_drop = input_cancel.clone().drop_guard();
    let mut task = tokio::task::spawn_blocking({
        let input_cancel = input_cancel.clone();
        let pending = pending.clone();
        move || {
            if !pending.is_active() {
                return Ok(None);
            }
            let requester = pending.requester.as_deref().unwrap_or("Unknown ACP server");
            collect_elicitation_input(
                requester,
                &message,
                &schema,
                &input_cancel,
                require_fresh_input,
            )
            .map(Some)
        }
    });
    let input = tokio::select! {
        result = &mut task => result??,
        _ = pending.closed() => {
            input_cancel.cancel();
            task.await??
        }
    };
    *has_prompted_elicitation |= input.is_some();
    if !pending.is_active() {
        if input.is_some() {
            discard_pending_input()?;
        }
        return Ok(None);
    }
    Ok(input)
}

pub fn collect_elicitation_input(
    requester: &str,
    message: &str,
    schema: &Value,
    cancel_token: &CancellationToken,
    require_fresh_input: bool,
) -> io::Result<ElicitationInput> {
    if cancel_token.is_cancelled() {
        return Ok(cancelled_input());
    }
    // Piped stdin may already contain the next --text conversation turn.
    // CLI elicitation has no separate answer channel for extension forms,
    // so leave queued input to the session and require a terminal here.
    if !io::stdin().is_terminal() {
        return Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "elicitation requires an interactive terminal",
        ));
    }
    let term = terminal::output();
    let input = collect_elicitation_input_inner(
        &term,
        requester,
        message,
        schema,
        cancel_token,
        require_fresh_input,
    );
    if terminal::input_closed()? {
        return Ok(cancelled_input());
    }
    let input = input?;
    if cancel_token.is_cancelled() || input.action == ElicitationAction::Cancel {
        discard_pending_input()?;
        term.write_line("")?;
        return Ok(cancelled_input());
    }
    Ok(input)
}

fn display_field(text: &str) -> String {
    sanitize_prompt_line(text).replace(['\n', '\t'], " ")
}

fn cancelled_input() -> ElicitationInput {
    ElicitationInput {
        action: ElicitationAction::Cancel,
        user_data: HashMap::new(),
    }
}

fn collect_elicitation_input_inner(
    term: &Term,
    requester: &str,
    message: &str,
    schema: &Value,
    cancel_token: &CancellationToken,
    require_fresh_input: bool,
) -> io::Result<ElicitationInput> {
    term.write_line(&format!("\nRequested by: {}", display_field(requester)))?;
    if !message.is_empty() {
        let message = sanitize_prompt_line(message).replace('\t', " ");
        let message = terminal::form_text(&message, term.size().1);
        term.write_line(&style(message).cyan().to_string())?;
    }
    term.flush()?;
    if require_fresh_input {
        // Wait until another form takes ownership so a completed form can leave typeahead for chat.
        discard_pending_input()?;
    }

    let properties = schema.get("properties").and_then(|p| p.as_object());

    if io::stdin().is_terminal() && io::stderr().is_terminal() {
        if let Some(select) = single_select(schema) {
            return prompt_single_select(select, cancel_token);
        }
    }

    match properties {
        Some(props) if !props.is_empty() => {}
        _ => {
            let prompt = if message.is_empty() {
                "Approve this action?"
            } else {
                "Approve?"
            };
            return match terminal::confirm(prompt, true, cancel_token)? {
                Some(true) => Ok(ElicitationInput {
                    action: ElicitationAction::Accept,
                    user_data: HashMap::new(),
                }),
                Some(false) => Ok(ElicitationInput {
                    action: ElicitationAction::Decline,
                    user_data: HashMap::new(),
                }),
                None => Ok(cancelled_input()),
            };
        }
    }

    let input = {
        let mut read_input = || read_line(cancel_token);
        let mut confirm =
            |label: &str, default: bool| terminal::confirm(label, default, cancel_token);
        let mut write_line = |line: &str| term.write_line(line);
        let mut write_prompt = |prompt: &str| {
            term.write_str(prompt)?;
            term.flush()
        };
        let width = || term.size().1;
        let mut prompt_io = PromptIo {
            read_input: &mut read_input,
            confirm: &mut confirm,
            write_line: &mut write_line,
            write_prompt: &mut write_prompt,
            width: &width,
        };
        collect_fields(schema, cancel_token, &mut prompt_io)?
    };
    if input.action == ElicitationAction::Accept {
        term.write_line("")?;
    }
    Ok(input)
}

struct PromptIo<'a> {
    read_input: &'a mut dyn FnMut() -> io::Result<Option<String>>,
    confirm: &'a mut dyn FnMut(&str, bool) -> io::Result<Option<bool>>,
    write_line: &'a mut dyn FnMut(&str) -> io::Result<()>,
    write_prompt: &'a mut dyn FnMut(&str) -> io::Result<()>,
    width: &'a dyn Fn() -> u16,
}

enum FieldRead {
    Cancelled,
    Blank,
    Value(Value),
}

fn collect_fields(
    schema: &Value,
    cancel_token: &CancellationToken,
    io: &mut PromptIo<'_>,
) -> io::Result<ElicitationInput> {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return Ok(ElicitationInput {
            action: ElicitationAction::Accept,
            user_data: HashMap::new(),
        });
    };
    let required: Vec<&str> = schema
        .get("required")
        .and_then(|r| r.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
        .unwrap_or_default();

    let mut data: HashMap<String, Value> = HashMap::new();

    for (name, field_schema) in properties {
        if cancel_token.is_cancelled() {
            return Ok(cancelled_input());
        }
        let is_required = required.contains(&name.as_str());
        let field_type = field_schema
            .get("type")
            .and_then(|t| t.as_str())
            .unwrap_or("string");
        let description = field_schema.get("description").and_then(|d| d.as_str());
        let default = field_schema.get("default");
        let enum_values = field_schema.get("enum").and_then(|e| e.as_array());

        if field_type == "boolean" {
            let label = match description {
                Some(desc) => format!("{} ({})", display_field(name), display_field(desc)),
                None => display_field(name),
            };
            let default_bool = default.and_then(|v| v.as_bool()).unwrap_or(false);

            match (io.confirm)(&label, default_bool)? {
                Some(v) => {
                    data.insert(name.clone(), Value::Bool(v));
                }
                None => return Ok(cancelled_input()),
            }
            continue;
        }

        if let Some(options) = enum_values {
            let opts: Vec<String> = options
                .iter()
                .filter_map(Value::as_str)
                .map(display_field)
                .collect();
            let options =
                terminal::form_text(&format!("Options: {}", opts.join(", ")), (io.width)());
            (io.write_line)(&style(options).dim().to_string())?;
        }

        let mut label = display_field(name);
        if let Some(desc) = description {
            label.push_str(&format!(" ({})", display_field(desc)));
        }
        if is_required {
            label.push('*');
        }
        if let Some(def) = default {
            label.push_str(&format!(" [{}]", display_field(&format_default(def))));
        }
        label.push(':');

        match read_validated_field(cancel_token, field_type, enum_values, &label, io)? {
            FieldRead::Cancelled => return Ok(cancelled_input()),
            FieldRead::Blank => {
                if let Some(value) = default.filter(|value| !value.is_null()) {
                    data.insert(name.clone(), value.clone());
                }
            }
            FieldRead::Value(value) => {
                data.insert(name.clone(), value);
            }
        }

        if is_required && !data.contains_key(name) {
            let missing = format!("Required field '{}' is missing", display_field(name));
            let missing = terminal::form_text(&missing, (io.width)());
            (io.write_line)(&style(missing).red().to_string())?;
            return Ok(ElicitationInput {
                action: ElicitationAction::Decline,
                user_data: HashMap::new(),
            });
        }
    }

    Ok(ElicitationInput {
        action: ElicitationAction::Accept,
        user_data: data,
    })
}

fn read_validated_field(
    cancel_token: &CancellationToken,
    field_type: &str,
    enum_values: Option<&Vec<Value>>,
    label: &str,
    io: &mut PromptIo<'_>,
) -> io::Result<FieldRead> {
    loop {
        if cancel_token.is_cancelled() {
            return Ok(FieldRead::Cancelled);
        }
        let rendered = terminal::form_text(label, (io.width)().saturating_sub(1));
        (io.write_prompt)(&format!("{} ", style(rendered).yellow()))?;

        let Some(input) = (io.read_input)()? else {
            return Ok(FieldRead::Cancelled);
        };
        if input.is_empty() {
            return Ok(FieldRead::Blank);
        }

        match parse_value(&input, field_type, enum_values) {
            Ok(value) => return Ok(FieldRead::Value(value)),
            Err(message) => {
                let rendered = terminal::form_text(&message, (io.width)());
                (io.write_line)(&style(rendered).red().to_string())?;
            }
        }
    }
}

fn single_select(schema: &Value) -> Option<SingleSelect<'_>> {
    let properties = schema.get("properties")?.as_object()?;
    if properties.len() != 1 {
        return None;
    }

    let (field_name, field_schema) = properties.iter().next()?;
    let description = field_schema.get("description").and_then(Value::as_str);
    let mut options: Vec<(SelectChoice, String)> =
        if let Some(one_of) = field_schema.get("oneOf").and_then(Value::as_array) {
            one_of
                .iter()
                .map(|option| {
                    let value = option.get("const")?.as_str()?;
                    let label = option.get("title").and_then(Value::as_str).unwrap_or(value);
                    Some((SelectChoice::Value(value.to_string()), label.to_string()))
                })
                .collect::<Option<_>>()?
        } else {
            field_schema
                .get("enum")?
                .as_array()?
                .iter()
                .map(|value| {
                    let value = value.as_str()?;
                    Some((SelectChoice::Value(value.to_string()), value.to_string()))
                })
                .collect::<Option<_>>()?
        };

    if options.is_empty() {
        return None;
    }

    let is_required = schema
        .get("required")
        .and_then(Value::as_array)
        .is_some_and(|required| {
            required
                .iter()
                .any(|value| value.as_str() == Some(field_name))
        });
    let default_value = field_schema
        .get("default")
        .and_then(Value::as_str)
        .map(|value| SelectChoice::Value(value.to_string()))
        .filter(|value| options.iter().any(|(option, _)| option == value));

    let initial_value = if !is_required && default_value.is_none() {
        options.push((SelectChoice::Skip, "Skip".to_string()));
        Some(SelectChoice::Skip)
    } else {
        default_value
    };

    Some(SingleSelect {
        field_name,
        description,
        options,
        initial_value,
    })
}

fn prompt_single_select(
    select: SingleSelect<'_>,
    cancel_token: &CancellationToken,
) -> io::Result<ElicitationInput> {
    let labels: Vec<_> = select
        .options
        .iter()
        .map(|(_, text)| display_field(text))
        .collect();
    let labels: Vec<_> = labels.iter().map(String::as_str).collect();
    let label = match select.description {
        Some(desc) => format!(
            "{} ({})",
            display_field(select.field_name),
            display_field(desc)
        ),
        None => display_field(select.field_name),
    };
    let initial_index = select
        .initial_value
        .and_then(|initial| {
            select
                .options
                .iter()
                .position(|(value, _)| *value == initial)
        })
        .unwrap_or(0);

    match terminal::choose(&label, &labels, initial_index, &[], cancel_token)?
        .map(|index| &select.options[index].0)
    {
        Some(SelectChoice::Value(value)) => Ok(ElicitationInput {
            action: ElicitationAction::Accept,
            user_data: HashMap::from([(
                select.field_name.to_string(),
                Value::String(value.clone()),
            )]),
        }),
        Some(SelectChoice::Skip) => Ok(ElicitationInput {
            action: ElicitationAction::Accept,
            user_data: HashMap::new(),
        }),
        None => Ok(cancelled_input()),
    }
}

#[cfg(unix)]
fn read_line(cancel_token: &CancellationToken) -> io::Result<Option<String>> {
    let mut reader = cancellable_stdin::Input::new(io::stdin().lock(), cancel_token)?;
    read_line_from(&mut reader)
}

#[cfg(windows)]
use terminal::read_line;

#[cfg(unix)]
pub fn discard_pending_input() -> io::Result<()> {
    if terminal::input_closed()? {
        return Ok(());
    }
    let cancel_token = CancellationToken::new();
    let mut input = cancellable_stdin::Input::new(io::stdin().lock(), &cancel_token)?;
    input.discard_terminal_input()
}

#[cfg(windows)]
pub fn discard_pending_input() -> io::Result<()> {
    terminal::discard_input()
}

#[cfg(not(any(unix, windows)))]
fn read_line(cancel_token: &CancellationToken) -> io::Result<Option<String>> {
    if cancel_token.is_cancelled() {
        return Ok(None);
    }
    let result = read_line_from(&mut io::stdin().lock());
    if cancel_token.is_cancelled() {
        return Ok(None);
    }
    result
}

#[cfg(not(any(unix, windows)))]
pub fn discard_pending_input() -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
mod cancellable_stdin {
    use super::*;
    use std::io::Read;
    use std::os::fd::AsRawFd;

    pub(super) struct Input<'a> {
        stdin: io::StdinLock<'a>,
        original_flags: libc::c_int,
        cancel_token: &'a CancellationToken,
    }

    impl<'a> Input<'a> {
        pub(super) fn new(
            stdin: io::StdinLock<'a>,
            cancel_token: &'a CancellationToken,
        ) -> io::Result<Self> {
            // Nonblocking reads close the race between readiness and a signal flushing stdin.
            let original_flags = unsafe { libc::fcntl(stdin.as_raw_fd(), libc::F_GETFL) };
            if original_flags < 0
                || unsafe {
                    libc::fcntl(
                        stdin.as_raw_fd(),
                        libc::F_SETFL,
                        original_flags | libc::O_NONBLOCK,
                    )
                } < 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(Self {
                stdin,
                original_flags,
                cancel_token,
            })
        }

        pub(super) fn discard_terminal_input(&mut self) -> io::Result<()> {
            // A programmatic SIGINT need not flush the terminal's unfinished line.
            if self.stdin.is_terminal()
                && unsafe { libc::tcflush(self.stdin.as_raw_fd(), libc::TCIFLUSH) } < 0
            {
                return Err(io::Error::last_os_error());
            }
            match self.stdin.fill_buf() {
                Ok(buffer) => {
                    let buffered = buffer.len();
                    self.stdin.consume(buffered);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                Err(error) => return Err(error),
            }
            Ok(())
        }
    }

    impl Read for Input<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let available = self.fill_buf()?;
            let count = buffer.len().min(available.len());
            buffer[..count].copy_from_slice(&available[..count]);
            self.consume(count);
            Ok(count)
        }
    }

    impl BufRead for Input<'_> {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            loop {
                if self.cancel_token.is_cancelled() {
                    return Err(io::ErrorKind::Interrupted.into());
                }
                // Rustyline's nonterminal input may already have buffered the next answer.
                match self.stdin.fill_buf() {
                    Ok(_) => return self.stdin.fill_buf(),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => return Err(error),
                }
                let mut descriptor = libc::pollfd {
                    fd: self.stdin.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // StdinLock keeps input exclusively owned until the read returns.
                if unsafe { libc::poll(&mut descriptor, 1, 50) } < 0 {
                    return Err(io::Error::last_os_error());
                }
                if descriptor.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
                    return Ok(&[]);
                }
            }
        }

        fn consume(&mut self, amount: usize) {
            self.stdin.consume(amount);
        }
    }

    impl Drop for Input<'_> {
        fn drop(&mut self) {
            // Restore the shared stdin description before handing input back to the CLI.
            unsafe { libc::fcntl(self.stdin.as_raw_fd(), libc::F_SETFL, self.original_flags) };
        }
    }
}

fn read_line_from(reader: &mut impl BufRead) -> io::Result<Option<String>> {
    let mut line = Vec::new();
    loop {
        // BufRead::read_line retries Interrupted instead of allowing cancellation.
        let available = match reader.fill_buf() {
            Ok(available) => available,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => return Ok(None),
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            break;
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(available.len(), |index| index + 1);
        line.extend_from_slice(&available[..consumed]);
        reader.consume(consumed);
        if newline.is_some() {
            break;
        }
    }

    let line = String::from_utf8(line).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "stream did not contain valid UTF-8",
        )
    })?;
    Ok(line.ends_with('\n').then(|| line.trim().to_string()))
}

fn format_default(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        _ => value.to_string(),
    }
}

fn parse_value(
    input: &str,
    field_type: &str,
    enum_values: Option<&Vec<Value>>,
) -> Result<Value, String> {
    if let Some(options) = enum_values {
        let valid: Vec<&str> = options.iter().filter_map(|v| v.as_str()).collect();
        if valid.contains(&input) {
            return Ok(Value::String(input.to_string()));
        }
        if let Ok(idx) = input.parse::<usize>() {
            if idx > 0 && idx <= valid.len() {
                return Ok(Value::String(valid[idx - 1].to_string()));
            }
        }
    }

    match field_type {
        "boolean" => {
            let lower = input.to_lowercase();
            Ok(Value::Bool(matches!(
                lower.as_str(),
                "true" | "yes" | "y" | "1"
            )))
        }
        "integer" => input
            .parse::<i64>()
            .map(|n| Value::Number(n.into()))
            .map_err(|_| format!("Invalid integer '{}'", display_rejected_input(input))),
        "number" => input
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map(Value::Number)
            .ok_or_else(|| format!("Invalid number '{}'", display_rejected_input(input))),
        _ => Ok(Value::String(input.to_string())),
    }
}

fn display_rejected_input(input: &str) -> String {
    let mut displayed = String::with_capacity(input.len());
    for character in input.chars() {
        if character.is_control() {
            displayed.extend(character.escape_debug());
        } else {
            displayed.push(character);
        }
    }
    displayed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::{BufReader, Cursor, Read};
    use test_case::test_case;

    #[test_case(json!({}); "confirmation")]
    #[test_case(json!({"properties": {"answer": {"type": "boolean"}}}); "boolean")]
    #[test_case(json!({"properties": {"answer": {"enum": ["yes", "no"]}}}); "selection")]
    #[test_case(json!({"properties": {"answer": {"type": "string"}}}); "freeform")]
    fn cancelled_token_never_collects_answers(schema: Value) {
        let token = CancellationToken::new();
        token.cancel();
        let result = collect_elicitation_input("Calendar", "", &schema, &token, false).unwrap();
        assert_eq!(result.action, ElicitationAction::Cancel);
        assert!(result.user_data.is_empty());
    }

    struct ScriptedReader {
        prefix: Cursor<&'static [u8]>,
        error: Option<io::ErrorKind>,
        suffix: Cursor<&'static [u8]>,
    }

    impl Read for ScriptedReader {
        fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
            let input = self.fill_buf()?;
            let count = input.len().min(output.len());
            output[..count].copy_from_slice(&input[..count]);
            self.consume(count);
            Ok(count)
        }
    }

    impl BufRead for ScriptedReader {
        fn fill_buf(&mut self) -> io::Result<&[u8]> {
            if self.prefix.position() < self.prefix.get_ref().len() as u64 {
                return self.prefix.fill_buf();
            }
            if let Some(error) = self.error.take() {
                return Err(error.into());
            }
            self.suffix.fill_buf()
        }

        fn consume(&mut self, amount: usize) {
            if self.prefix.position() < self.prefix.get_ref().len() as u64 {
                self.prefix.consume(amount);
            } else {
                self.suffix.consume(amount);
            }
        }
    }

    #[test]
    fn nonterminal_eof_cancels_elicitation_input() {
        assert_eq!(read_line_from(&mut Cursor::new([])).unwrap(), None);
    }

    #[test]
    fn blank_line_accepts_the_field_default() {
        assert_eq!(
            read_line_from(&mut Cursor::new(b"\n")).unwrap(),
            Some(String::new())
        );
    }

    #[test]
    fn partial_line_at_eof_cancels_elicitation_input() {
        assert_eq!(read_line_from(&mut Cursor::new(b"partial")).unwrap(), None);
    }

    #[test_case(""; "before any input")]
    #[test_case("partial"; "after partial input")]
    fn interrupted_read_cancels_elicitation_input(prefix: &'static str) {
        let mut reader = ScriptedReader {
            prefix: Cursor::new(prefix.as_bytes()),
            error: Some(io::ErrorKind::Interrupted),
            suffix: Cursor::new(b"later input\n"),
        };

        assert_eq!(read_line_from(&mut reader).unwrap(), None);
        assert_eq!(
            read_line_from(&mut reader).unwrap(),
            Some("later input".to_string())
        );
    }

    #[test_case(1; "split unicode")]
    #[test_case(64; "multiple lines in one buffer")]
    fn buffered_read_preserves_unicode_and_the_next_line(capacity: usize) {
        let mut reader = BufReader::with_capacity(capacity, Cursor::new(" café \r\nnext\n"));

        assert_eq!(read_line_from(&mut reader).unwrap(), Some("café".into()));
        assert_eq!(read_line_from(&mut reader).unwrap(), Some("next".into()));
        assert_eq!(read_line_from(&mut reader).unwrap(), None);
    }

    #[test_case(b"\xff\n"; "complete line")]
    #[test_case(b"\xff"; "partial line at eof")]
    fn invalid_utf8_returns_an_error(input: &[u8]) {
        assert_eq!(
            read_line_from(&mut Cursor::new(input)).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn non_interruption_errors_are_propagated_without_reading_more() {
        let mut reader = ScriptedReader {
            prefix: Cursor::new(b"partial"),
            error: Some(io::ErrorKind::PermissionDenied),
            suffix: Cursor::new(b"later input\n"),
        };

        assert_eq!(
            read_line_from(&mut reader).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            read_line_from(&mut reader).unwrap(),
            Some("later input".to_string())
        );
    }

    #[test]
    fn builds_required_enum_select_with_default() {
        let schema = json!({
            "type": "object",
            "properties": {
                "color": {
                    "type": "string",
                    "enum": ["red", "green"],
                    "default": "green"
                }
            },
            "required": ["color"]
        });

        let select = single_select(&schema).unwrap();

        assert_eq!(select.field_name, "color");
        assert_eq!(
            select.options,
            vec![
                (SelectChoice::Value("red".to_string()), "red".to_string()),
                (
                    SelectChoice::Value("green".to_string()),
                    "green".to_string()
                )
            ]
        );
        assert_eq!(
            select.initial_value,
            Some(SelectChoice::Value("green".to_string()))
        );
    }

    #[test]
    fn optional_select_defaults_to_skip() {
        let schema = json!({
            "type": "object",
            "properties": {
                "color": { "type": "string", "enum": ["", "green"] }
            }
        });

        let select = single_select(&schema).unwrap();

        assert_eq!(select.initial_value, Some(SelectChoice::Skip));
        assert_eq!(select.options.last().unwrap().0, SelectChoice::Skip);
        assert_eq!(
            select.options.first().unwrap().0,
            SelectChoice::Value(String::new())
        );
    }

    #[test]
    fn uses_one_of_titles_as_labels() {
        let schema = json!({
            "type": "object",
            "properties": {
                "size": {
                    "oneOf": [
                        { "const": "s", "title": "Small" },
                        { "const": "l", "title": "Large" }
                    ]
                }
            },
            "required": ["size"]
        });

        let select = single_select(&schema).unwrap();

        assert_eq!(select.options[0].0, SelectChoice::Value("s".to_string()));
        assert_eq!(select.options[0].1, "Small");
        assert_eq!(select.options[1].0, SelectChoice::Value("l".to_string()));
        assert_eq!(select.options[1].1, "Large");
    }

    #[test_case(json!({}); "missing properties")]
    #[test_case(json!({ "properties": {} }); "empty properties")]
    #[test_case(json!({
        "properties": {
            "first": { "enum": ["a"] },
            "second": { "enum": ["b"] }
        }
    }); "multiple properties")]
    #[test_case(json!({
        "properties": { "choice": { "enum": ["a", 2] } }
    }); "non-string enum value")]
    #[test_case(json!({
        "properties": {
            "choice": { "oneOf": [{ "const": "a" }, { "type": "string" }] }
        }
    }); "oneOf branch without const")]
    fn unsupported_schema_does_not_build_select(schema: Value) {
        assert!(single_select(&schema).is_none());
    }

    #[test_case("integer", "1e3"; "integer exponent")]
    #[test_case("integer", "1,000"; "integer thousands separator")]
    #[test_case("integer", "abc"; "integer letters")]
    #[test_case("number", "1,5"; "number decimal comma")]
    #[test_case("number", "NaN"; "number nan")]
    #[test_case("number", "inf"; "number infinity")]
    #[test_case("number", "-inf"; "number negative infinity")]
    #[test_case("number", "abc"; "number letters")]
    fn parse_value_rejects_invalid_numbers(field_type: &str, input: &str) {
        let error = parse_value(input, field_type, None).unwrap_err();
        assert!(error.contains(input), "{error}");
        if field_type == "integer" {
            assert!(error.contains("integer"), "{error}");
        } else {
            assert!(error.contains("number"), "{error}");
        }
    }

    #[test_case("integer", "0", json!(0); "integer zero")]
    #[test_case("integer", "42", json!(42); "integer positive")]
    #[test_case("integer", "-7", json!(-7); "integer negative")]
    #[test_case("number", "1.5", json!(1.5); "number decimal")]
    #[test_case("number", "-2.25", json!(-2.25); "number negative decimal")]
    #[test_case("number", "1e3", json!(1000.0); "number exponent")]
    #[test_case("number", "0", json!(0.0); "number zero")]
    fn parse_value_accepts_valid_numbers(field_type: &str, input: &str, expected: Value) {
        assert_eq!(parse_value(input, field_type, None).unwrap(), expected);
    }

    #[test]
    fn parse_value_escapes_control_characters_in_numeric_errors() {
        let ansi = "\u{1b}[31mabc\u{1b}[0m";
        let error = parse_value(ansi, "number", None).unwrap_err();
        assert!(!error.chars().any(char::is_control), "{error:?}");
        assert!(error.contains("\\u{1b}[31mabc\\u{1b}[0m"), "{error}");
        assert!(!error.contains(ansi), "{error:?}");

        let error = parse_value("1\r2", "integer", None).unwrap_err();
        assert!(!error.chars().any(char::is_control), "{error:?}");
        assert!(error.contains("1\\r2"), "{error}");
        assert!(!error.contains('\r'), "{error:?}");

        for printable in ["1e3", "1,5", "1,000", "inf"] {
            assert_eq!(display_rejected_input(printable), printable);
        }
    }

    #[test]
    fn numeric_parse_error_does_not_print_raw_control_bytes() {
        let schema = note_then_qty(false, "number", None);
        let (input, events) = collect_scripted(
            &schema,
            "kept\n\u{1b}[31mabc\u{1b}[0m\n2.5\n",
            &CancellationToken::new(),
        );

        assert_eq!(input.action, ElicitationAction::Accept);
        assert_eq!(input.user_data.get("qty"), Some(&json!(2.5)));
        let error = events
            .iter()
            .find(|event| event.contains("Invalid number"))
            .expect("parse error was shown");
        assert!(error.contains("\\u{1b}[31mabc\\u{1b}[0m"), "{error}");
        assert!(!error.contains("\u{1b}[31mabc\u{1b}[0m"), "{error:?}");
        assert!(!error.contains('\r'), "{error:?}");
    }

    #[test]
    fn parse_value_keeps_string_boolean_and_enum_behavior() {
        assert_eq!(
            parse_value("hello", "string", None).unwrap(),
            json!("hello")
        );
        assert_eq!(parse_value("yes", "boolean", None).unwrap(), json!(true));
        assert_eq!(parse_value("no", "boolean", None).unwrap(), json!(false));

        let options = vec![json!("red"), json!("green")];
        assert_eq!(
            parse_value("green", "string", Some(&options)).unwrap(),
            json!("green")
        );
        assert_eq!(
            parse_value("2", "string", Some(&options)).unwrap(),
            json!("green")
        );
        assert_eq!(
            parse_value("blue", "string", Some(&options)).unwrap(),
            json!("blue")
        );
    }

    fn collect_scripted(
        schema: &Value,
        script: &str,
        cancel_token: &CancellationToken,
    ) -> (ElicitationInput, Vec<String>) {
        let mut reader = Cursor::new(script);
        collect_with_reader(schema, cancel_token, || read_line_from(&mut reader))
    }

    fn collect_with_reader(
        schema: &Value,
        cancel_token: &CancellationToken,
        mut read_input: impl FnMut() -> io::Result<Option<String>>,
    ) -> (ElicitationInput, Vec<String>) {
        let events = std::cell::RefCell::new(Vec::new());
        let mut confirm = |_label: &str, _default: bool| -> io::Result<Option<bool>> {
            Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unexpected boolean prompt",
            ))
        };
        let mut write_line = |line: &str| {
            events.borrow_mut().push(format!("LINE {line}"));
            Ok(())
        };
        let mut write_prompt = |prompt: &str| {
            events.borrow_mut().push(format!("PROMPT {prompt}"));
            Ok(())
        };
        let width = || 80u16;
        let mut prompt_io = PromptIo {
            read_input: &mut read_input,
            confirm: &mut confirm,
            write_line: &mut write_line,
            write_prompt: &mut write_prompt,
            width: &width,
        };
        let input = collect_fields(schema, cancel_token, &mut prompt_io).unwrap();
        (input, events.into_inner())
    }

    fn prompt_count(events: &[String], field: &str) -> usize {
        events
            .iter()
            .filter(|event| event.starts_with("PROMPT ") && event.contains(field))
            .count()
    }

    fn note_then_qty(required: bool, qty_type: &str, default: Option<Value>) -> Value {
        let mut qty = json!({ "type": qty_type });
        if let Some(default) = default {
            qty["default"] = default;
        }
        let mut schema = json!({
            "properties": {
                "note": { "type": "string" },
                "qty": qty
            }
        });
        if required {
            schema["required"] = json!(["qty"]);
        }
        schema
    }

    #[test]
    fn optional_integer_reprompts_invalid_input_and_keeps_prior_answers() {
        let schema = note_then_qty(false, "integer", None);
        let (input, events) =
            collect_scripted(&schema, "kept\n1e3\n12\n", &CancellationToken::new());

        assert_eq!(input.action, ElicitationAction::Accept);
        assert_eq!(input.user_data.get("note"), Some(&json!("kept")));
        assert_eq!(input.user_data.get("qty"), Some(&json!(12)));
        assert_eq!(prompt_count(&events, "note"), 1);
        assert_eq!(prompt_count(&events, "qty"), 2);
        assert!(events
            .iter()
            .any(|event| event.contains("Invalid integer '1e3'")));
    }

    #[test]
    fn optional_number_blank_follow_up_skips_the_field() {
        let schema = note_then_qty(false, "number", None);
        let (input, events) = collect_scripted(&schema, "kept\n1,5\n\n", &CancellationToken::new());

        assert_eq!(input.action, ElicitationAction::Accept);
        assert_eq!(input.user_data.get("note"), Some(&json!("kept")));
        assert!(!input.user_data.contains_key("qty"));
        assert_eq!(prompt_count(&events, "note"), 1);
        assert_eq!(prompt_count(&events, "qty"), 2);
        assert!(events
            .iter()
            .any(|event| event.contains("Invalid number '1,5'")));
    }

    #[test]
    fn optional_integer_blank_follow_up_applies_the_default() {
        let schema = note_then_qty(false, "integer", Some(json!(5)));
        let (input, events) = collect_scripted(&schema, "kept\nabc\n\n", &CancellationToken::new());

        assert_eq!(input.action, ElicitationAction::Accept);
        assert_eq!(input.user_data.get("note"), Some(&json!("kept")));
        assert_eq!(input.user_data.get("qty"), Some(&json!(5)));
        assert_eq!(prompt_count(&events, "qty"), 2);
    }

    #[test]
    fn required_integer_reprompts_invalid_input_instead_of_declining() {
        let schema = note_then_qty(true, "integer", None);
        let (input, events) =
            collect_scripted(&schema, "kept\n1,000\n9\n", &CancellationToken::new());

        assert_eq!(input.action, ElicitationAction::Accept);
        assert_eq!(input.user_data.get("note"), Some(&json!("kept")));
        assert_eq!(input.user_data.get("qty"), Some(&json!(9)));
        assert_eq!(prompt_count(&events, "note"), 1);
        assert_eq!(prompt_count(&events, "qty"), 2);
        assert!(events
            .iter()
            .any(|event| event.contains("Invalid integer '1,000'")));
    }

    #[test]
    fn blank_required_number_without_default_still_declines() {
        let schema = note_then_qty(true, "number", None);
        let (input, _) = collect_scripted(&schema, "kept\n\n", &CancellationToken::new());

        assert_eq!(input.action, ElicitationAction::Decline);
        assert!(input.user_data.is_empty());
    }

    #[test]
    fn blank_follow_up_on_required_number_without_default_still_declines() {
        let schema = note_then_qty(true, "number", None);
        let (input, events) = collect_scripted(&schema, "kept\nNaN\n\n", &CancellationToken::new());

        assert_eq!(input.action, ElicitationAction::Decline);
        assert!(input.user_data.is_empty());
        assert_eq!(prompt_count(&events, "qty"), 2);
    }

    #[test]
    fn eof_during_numeric_reprompt_cancels() {
        let schema = note_then_qty(false, "integer", None);
        let (input, events) = collect_scripted(&schema, "kept\n1e3\n", &CancellationToken::new());

        assert_eq!(input.action, ElicitationAction::Cancel);
        assert!(input.user_data.is_empty());
        assert_eq!(prompt_count(&events, "qty"), 2);
    }

    #[test]
    fn cancellation_during_numeric_reprompt_cancels() {
        let schema = note_then_qty(true, "number", None);
        let cancel_token = CancellationToken::new();
        let mut reader = Cursor::new("kept\ninf\n2.5\n");
        let token = cancel_token.clone();
        let (input, events) = collect_with_reader(&schema, &cancel_token, || {
            let line = read_line_from(&mut reader)?;
            if line.as_deref() == Some("inf") {
                token.cancel();
            }
            Ok(line)
        });

        assert_eq!(input.action, ElicitationAction::Cancel);
        assert!(input.user_data.is_empty());
        assert_eq!(prompt_count(&events, "note"), 1);
        assert_eq!(prompt_count(&events, "qty"), 1);
        assert!(events
            .iter()
            .any(|event| event.contains("Invalid number 'inf'")));
    }
}
