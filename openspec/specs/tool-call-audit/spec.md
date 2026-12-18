# tool-call-audit Specification

## Purpose

Keep a durable, append-only record of every tool request the agent makes, without storing the tool arguments themselves, so an operator can reconstruct what the agent did in a session and gate selected tools behind approval.

## Requirements

### Requirement: Every tool request is recorded
The system SHALL append exactly one line to the audit file `audit.jsonl`, located in goose's state directory, for each tool request that reaches tool approval, before the tool runs. The audit SHALL NOT change the decision for a request it records successfully unless another requirement of this capability says so.

#### Scenario: One line per tool request
- **WHEN** the agent emits two tool requests in one turn and the audit file is writable
- **THEN** two new lines are appended to `audit.jsonl`, one per tool request
- **AND** the audit returns no inspection result for either request, so it does not change their decision

#### Scenario: Audit file and directory are created on first use
- **WHEN** the state directory or `audit.jsonl` does not exist yet and a tool request arrives
- **THEN** the directory and file are created and the line is written

#### Scenario: Existing lines are preserved
- **WHEN** `audit.jsonl` already contains lines from an earlier session
- **THEN** new lines are appended after them and earlier lines are unchanged

### Requirement: Audit line format
Each audit line SHALL be a single JSON object terminated by a newline with at least the fields `ts` (RFC 3339 UTC timestamp), `session_id`, `tool_request_id`, `tool_name` and `args_sha256` (lowercase hex SHA-256 of the tool arguments serialized as compact JSON).

#### Scenario: Fields present and parseable
- **WHEN** a tool request for tool `developer__shell` with arguments `{"command":"ls"}` is recorded in session `s1`
- **THEN** the new line parses as JSON with `session_id` = `s1`, `tool_name` = `developer__shell`, a valid RFC 3339 `ts`, the request's id in `tool_request_id`, and a 64-character hex `args_sha256`

#### Scenario: Same arguments give the same hash
- **WHEN** two tool requests carry identical arguments
- **THEN** both lines have the same `args_sha256`

#### Scenario: Malformed tool request is still recorded
- **WHEN** a tool request's call could not be parsed (no tool name or arguments available)
- **THEN** a line is still written with `tool_request_id` set and `tool_name` and `args_sha256` set to `null`

### Requirement: Audit file is readable only by its owner
On Unix systems the system SHALL create `audit.jsonl` with file mode 0600 (read and write for the owning user only).

#### Scenario: New audit file has mode 0600
- **WHEN** `audit.jsonl` does not exist and the first tool request is recorded on a Unix system
- **THEN** the created file's permission bits are 0600

### Requirement: Raw arguments are never written
The audit file SHALL NOT contain the raw tool arguments or any substring of their values.

#### Scenario: Secret-looking argument is not stored
- **WHEN** a tool request has arguments `{"command":"echo sk-test-SECRET123"}`
- **THEN** the written line does not contain `sk-test-SECRET123` nor the text `echo`

### Requirement: Approval list
The system SHALL read the configuration parameter `GOOSE_AUDIT_ASK` (a comma-separated list of tool names, surrounding whitespace ignored, also settable as an environment variable) and SHALL require user approval, with a message naming the tool, for any recorded tool request whose tool name is in that list. This SHALL apply in every goose mode, including Auto.

#### Scenario: Listed tool requires approval
- **WHEN** `GOOSE_AUDIT_ASK` is `developer__shell, computercontroller__web_fetch` and the agent requests `developer__shell`
- **THEN** the request is recorded and the audit's decision is RequireApproval with a message that names `developer__shell`

#### Scenario: Unlisted tool is not gated by the audit
- **WHEN** `GOOSE_AUDIT_ASK` is `developer__shell` and the agent requests `developer__text_editor`
- **THEN** the request is recorded and the audit returns no inspection result for it

#### Scenario: Parameter unset
- **WHEN** `GOOSE_AUDIT_ASK` is not set
- **THEN** no tool request requires approval because of the audit

### Requirement: Fail closed when the record cannot be written
If the audit line for a tool request cannot be written, the system SHALL deny that tool request so it does not run, and SHALL emit an error-level log event naming the failure. The denial SHALL take effect regardless of goose mode and of other inspectors' decisions.

#### Scenario: Unwritable audit path denies the tool
- **WHEN** the audit file cannot be opened or written (for example its location is a directory or is read-only)
- **THEN** the audit's decision for every tool request in that batch is Deny with a reason stating the audit record could not be written
- **AND** the tool is not executed

### Requirement: Audit runs before the other inspectors
The audit SHALL be the first tool inspector registered, so it is invoked before every other inspector for each batch of tool requests.

#### Scenario: Another inspector's approval message is preserved
- **WHEN** the audit records a tool request that it does not gate and another inspector requires approval for it with a message (for example the security inspector's alert)
- **THEN** the approval prompt shown to the user is that inspector's message

#### Scenario: Registration order
- **WHEN** the agent's tool inspection manager is created
- **THEN** the first inspector name in its list is `audit`, followed by the inspectors that existed before this change
