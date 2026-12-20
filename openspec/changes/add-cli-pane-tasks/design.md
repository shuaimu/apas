## Context

The project host already launches terminal tabs with an initial instruction and reads provider transcripts. Numeric pane identifiers can be reused. A Codex tab receives its native conversation ID only after the host has identified the rollout.

## Goals / Non-Goals

Give a second CLI process the answer to the exact turn it submitted and let it continue that conversation. Keep the existing permissions and visibility of an interactive terminal. No background schedule, provider fallback, independent verification, publication or new pane kind is involved.

## Decisions

- Use authenticated JSON under `/projects/`. Each operation can run from a fresh process with the existing APAS login. The server keeps the submitting account and current task result in SQLite so callers need no workspace files or long-lived connection.
- Reuse pane allocation, target authorization, policy checks, initial terminal input and normal roster persistence. Require a capable running instance. A dedicated task ID and increasing turn distinguish the user's work from a numeric pane ID and late events.
- Observe native transcript evidence on the project host. Check the actual terminal and conversation before submitting a follow-up or interrupt. An idle indicator and a terminal's screen text cannot establish success.
- Return quickly on mutation. Wait polls reads with a bounded request timeout and a caller-controlled overall timeout. Never repeat a mutation to recover a missed reply.

## Risks / Trade-offs

- A terminal can need human attention. Expose this state when the provider reports it and keep the dashboard available.
- A disconnected or replaced host can make delivery uncertain. Fail closed on identity loss, preserve the last known result and let the caller inspect the exact task.
- An interactive tab has the host account's privileges. Its result describes one provider turn and carries no independent verification guarantee.

## Migration Plan

Upgrade the server, then the project host and command-line clients. The table is additive. An older host cannot accept task launches. Existing terminal clients need no upgrade. Let active turns settle before rolling back and keep the database and tabs.
