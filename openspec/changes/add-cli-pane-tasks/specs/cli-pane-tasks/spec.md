## Purpose

Let an authenticated caller run one prompt in a visible project terminal, collect its answer and continue the same conversation from another process.

## ADDED Requirements

### Requirement: Noninteractive commands

APAS SHALL provide `run --provider codex --prompt TEXT`, `status TASK_ID`, `wait TASK_ID`, `resume TASK_ID --prompt TEXT` and `stop TASK_ID`. Each command SHALL accept `--json` for a single machine-readable response. Task operations SHALL work without a TUI, login dialog, automatic upgrade or local daemon startup.

#### Scenario: Launch and collect a result

- **WHEN** a caller submits an allowed prompt to a running project
- **THEN** run returns a task identifier and the project shows a terminal tab
- **AND** a separate process can read its status and wait for the final answer

#### Scenario: Timeout

- **WHEN** wait reaches its requested timeout before a terminal outcome
- **THEN** it exits unsuccessfully, identifies the task and leaves the turn running

### Requirement: A result belongs to a specific turn

APAS SHALL require evidence of the submitted prompt and its corresponding provider completion before returning a successful result. It SHALL distinguish starting, running, waiting for input, completion, failure and interruption. A stopped or failed turn SHALL cause wait to exit unsuccessfully.

#### Scenario: Partial reply

- **WHEN** a tool preamble appears or the terminal starts before the provider finishes
- **THEN** neither event alone completes the task

#### Scenario: Continue after collecting the reply

- **WHEN** a caller resumes a completed task with another prompt
- **THEN** APAS keeps its identifier and conversation, advances the turn and clears the previous result
- **AND** a second concurrent resume cannot submit another prompt for the same turn

#### Scenario: Stop in progress

- **WHEN** the caller stops a running task
- **THEN** APAS targets only its terminal and distinguishes a stop request from a confirmed stop
- **AND** unrelated tabs and worktrees are preserved

### Requirement: Access and identity

The server SHALL enforce account, project, machine, capability and launch policy restrictions. APAS SHALL reject control of a closed or replaced task tab and SHALL NOT replay a mutation automatically after an ambiguous failure.

#### Scenario: Denied launch

- **WHEN** a caller lacks runtime access or the provider is disallowed
- **THEN** APAS refuses the launch without starting the provider

#### Scenario: Stale handle

- **WHEN** the original tab has closed and another tab has reused its number
- **THEN** a follow-up or interrupt for the old task never reaches the new tab
