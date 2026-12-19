# threat-model Specification

## Purpose

TBD - created by archiving change add-threat-model. Update Purpose after archive.

## Requirements

### Requirement: Threat model document exists
The fork SHALL contain `docs/threat-model.md`, in English, whose header states the version, the date and the `platform` commit it describes.

#### Scenario: Header identifies the code it describes
- **WHEN** a reviewer opens `docs/threat-model.md`
- **THEN** the header shows a version number, a date and a commit hash that exists on branch `platform`

### Requirement: Untrusted inputs mapped to inspectors
The document SHALL list every source of untrusted content in a default session (at least: user prompt, tool results, web/fetched content, MCP extension output, local files, skills and recipes) and, for each, name the inspectors registered in `create_tool_inspection_manager` that see it and the action each can take, or state that no inspector sees it.

#### Scenario: Every registered inspector appears
- **WHEN** the reviewer compares the table with `create_tool_inspection_manager` in `crates/goose/src/agents/services.rs`
- **THEN** each registered inspector (audit, security, egress, adversary, permission, repetition) appears at least once, and none that is not registered is listed as active

#### Scenario: Log-only paths are explicit
- **WHEN** an inspector only records or detects without changing the decision (for example egress returning `Allow`)
- **THEN** the table marks it "log only", not as a control

### Requirement: Claims are verifiable
Every statement about goose behavior SHALL cite a file path and symbol on `platform`; statements from external sources SHALL cite the source; inferences SHALL be marked "(inferred)".

#### Scenario: Sampled citations hold
- **WHEN** the evaluator checks at least 10 code citations against the repository
- **THEN** every checked file and symbol exists and supports the statement

### Requirement: Lethal trifecta check
The document SHALL state, for the default session configuration, which enabled tools or extensions provide private-data access, exposure to untrusted content and external communication, and whether all three coexist.

#### Scenario: Trifecta verdict present
- **WHEN** the reviewer reads the trifecta section
- **THEN** it names at least one tool per leg (or "none") with a citation and gives a yes/no verdict

### Requirement: Open risks linked to the debt register
Each open risk SHALL have a severity and either an existing `DT-xx` id from `docs_pathv3/07-deuda-tecnica.md` or the label "proposed DT".

#### Scenario: No orphan risks
- **WHEN** the reviewer reads the open-risks section
- **THEN** every entry has a severity and a DT id or "proposed DT"

### Requirement: Per-phase update policy
The document SHALL state that it is re-approved by the architect at the end of every phase and SHALL keep a changelog.

#### Scenario: Changelog entry for v1
- **WHEN** v1 is approved
- **THEN** the changelog has an entry with the date and "v1"
