## Why

A script or another coding agent can invoke a provider directly, but then the project loses the tab it could use to follow that work. APAS needs a noninteractive command that starts a turn, returns an identifier and lets the caller continue the conversation later.

## What Changes

- Add `apas run`, `status`, `wait`, `resume` and `stop`, with human-readable output and a JSON contract for automation.
- Run in an ordinary policy-approved terminal tab of a running project. Preserve the tab and its conversation for follow-ups.
- Correlate a prompt with provider evidence before returning a final answer. Keep a stopped turn, a timeout and a failed launch distinguishable from success.
- Keep recurring jobs, managed teams, legacy panes and the default invocation unchanged.

## Capabilities

### New Capabilities

- `cli-pane-tasks` covers launching, monitoring, continuing and interrupting a terminal conversation from the CLI.

### Modified Capabilities

None.

## Impact

This affects the CLI, project runtime, server and shared contracts. Existing dashboard clients can use the resulting tabs as usual.
