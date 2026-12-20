## 1. Contracts and commands

- [x] 1.1 Define the task response, prompt validation, host capability and turn-scoped protocol.
- [x] 1.2 Implement the five commands, JSON and text output, wait timeouts and process exit codes.

## 2. Project and host

- [x] 2.1 Persist the current turn and result, enforce access and allocate an allowed terminal on the selected instance.
- [x] 2.2 Track terminal and conversation identity, report confirmed outcomes, and handle follow-ups and interrupts.

## 3. Verification

- [x] 3.1 Cover authorization, correlation, failure, concurrency, interruption and the end-to-end CLI workflow with local fixtures.
- [x] 3.2 Document commands and operating limits and run the relevant workspace, release build, runbook and specification checks.

## Verification notes

`scripts/test_cli_pane_tasks.py` exercises the binaries on loopback with
temporary accounts and stand-in providers. It covers two running instances,
concurrent callers, the dashboard WebSocket, terminal ownership, early
interruption, missing replies, account and tab restrictions, and restart.

Separate Linux checks used Codex 0.179.0 and Claude Code 2.1.353 in isolated
homes with a local model stub and loopback-only networking. Both accepted a
follow-up in the same conversation and continued after an interrupted stream.
Codex also confirmed an interrupt requested immediately after launch under
tmux. Claude could cancel before the first streamed token without recording
the interruption. The caller received the unconfirmed-stop error in that case.
These checks did not use upstream model services or production credentials.
