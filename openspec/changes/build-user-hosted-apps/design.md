## Context

An interactive task can change the shared checkout with the privileges of a terminal. The existing unattended execution profiles require specific verified machines and images and remain disabled. A web app composed from a constrained set of files can be built without a shell agent, arbitrary dependencies or repository access.

## Goals / Non-Goals

Give a machine owner a short path from a brief to a running, editable app with a durable record of which checks passed. The first stack supports client UI and persistent JSON state. Database migrations, arbitrary backend code, multi-user app authentication, importing arbitrary repositories, recurring work and public hosting require separate decisions.

## Decisions

1. A foreground, opt-in host uses an outbound authenticated WebSocket. APAS routes bounded requests only to the signed-in owner's selected connection. This lets a phone reach a laptop behind NAT without opening a development port or exposing generic port forwarding. The server sees the requests and results in transit. Each host stores its own SQLite history scoped to server and owner. A disconnected host remains unavailable until it reconnects. A second instance must never silently inherit a pending request.
2. A versioned local Node package provides the builder, browser checks and delivery. The CLI manages setup from pinned dependencies and starts it using the current login. Keep the dependencies out of the ordinary daemon and out of generated projects at runtime. The app host uses only explicitly configured provider endpoints. It sends model instructions, the app brief, code, acceptance flows and change context. It never sends the user's saved records or credentials in a prompt.
3. The model returns bounded React TSX, CSS, initial data and structured test steps. Trusted code compiles in memory with an import allowlist. Generated code has no host commands, npm install, filesystem access or server transitions. Use a sandboxed opaque-origin preview with strict content policy. A narrow message channel connects one active frame to its own versioned test data. The host checks builds on fresh synthetic data in network-blocked sandboxed Chromium with explicit time, retry and input limits. Prior acceptance checks survive a follow-up. Render and interaction checks count as evidence only for that candidate.
4. Keep one build per app at a time, retain failure details, reject stale writes and record an interrupted build after restart. Immutable successes contain the source and runnable artifact. Restore moves the active code while preserving data, independent of any release. Model calls require a new user action after exhaustion or cancellation.
5. A downloadable project includes source, a prebuilt UI and a fixed Node and SQLite service. A separate click can start the verified version on loopback with separate data and access control. GitHub uses an explicitly configured repository and token for a new branch and draft PR. Record uncertain publication and avoid blindly replaying a write. Never merge or replace a default branch.
6. The owner can also edit the two source files in the workspace. These edits use a single verification attempt, pinned to the current version, with no model calls or test retirement. Owners can try the whole edit and release workflow using just the example.

## Risks / Trade-offs

- Local compute goes away when the host sleeps. Show disconnection and refresh on reconnect. Long-lived service operation belongs to the owner.
- Generated UI is untrusted. Restrict its capabilities, keep preview records disposable and separate from production data, check the actual rendering and require review before release. A passing browser test cannot certify the business logic.
- Model retries incur usage. Bound calls and output, expose measured usage and let the owner stop a run. An in-flight request can still incur cost.
- Existing panes are unrestricted. Avoid launching them, altering worker qualification or sharing app host credentials with an AI process.

## Migration Plan

Roll out the additive server routes, web workspace, then the optional CLI setup. Older installations continue to use the existing project UI. Roll back by stopping the app host and reverting clients before removing the routes. Retain user data and releases. Neither direction changes autonomous job settings.
