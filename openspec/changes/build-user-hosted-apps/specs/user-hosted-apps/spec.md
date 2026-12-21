## Purpose

Let an APAS account owner build, exercise and ship a web application on a machine and model account they control.

## ADDED Requirements

### Requirement: Private app hosts

The system SHALL route app commands only to the active account's explicitly connected host, keep third-party credentials local and leave ordinary machines, terminals and worker grants unchanged.

#### Scenario: A machine connects
- **WHEN** an owner starts an app host and opens Apps in the browser
- **THEN** the owner can select that host and see its available models and publication targets without credential values

#### Scenario: Manage a connection
- **WHEN** the owner connects a model or GitHub account from the CLI
- **THEN** the local host stores its key privately for that server and account, exposes only the configured names to the Apps workspace and supports removing it locally

#### Scenario: Replace an active connection
- **WHEN** the owner removes or replaces a saved connection while Apps is running
- **THEN** private deployments stay up and a pending action with the old selection cannot call the replacement account

#### Scenario: Unauthorized access or transport loss
- **WHEN** another account requests the same host or the selected connection disappears during a request
- **THEN** the server refuses access or reports the request as unconfirmed and never forwards it to another connection

### Requirement: Bounded app creation and iteration

An owner SHALL be able to create an app from a brief and request changes using the current verified source and durable requirements. Each request MUST have finite work limits and visible progress, stop, failure and recovery behavior.

#### Scenario: A working change
- **WHEN** a candidate builds, renders on phone and desktop and passes its interaction checks
- **THEN** the host retains a new verified version, collected evidence and available usage for review

#### Scenario: A regression
- **WHEN** a new candidate breaks an earlier acceptance flow
- **THEN** the host reports the failure to the builder within the selected attempt limit and preserves the previous working version until checks pass

#### Scenario: An owner edits source directly
- **WHEN** the owner submits a TSX or CSS edit to the current version
- **THEN** the host runs all its existing checks with no model call and keeps the old version active if any fail

#### Scenario: An interrupted change
- **WHEN** a user cancels, a run exhausts its limit or a host restarts mid-build
- **THEN** the attempt is recorded without activating failed code or automatically resending the request

### Requirement: Private interactive preview and version history

The owner SHALL be able to use the app from a browser or phone, persist test data on the selected host, inspect source and checks, and restore a verified version without changing deployed code or data.

#### Scenario: Feedback and restore
- **WHEN** the owner adds a record, requests a change and later restores the earlier code
- **THEN** that record survives a reload and both code versions remain available

#### Scenario: Stale preview
- **WHEN** a previous version or conflicting client attempts to overwrite saved data
- **THEN** the system refuses the stale write and makes a refresh available

#### Scenario: Preview isolation
- **WHEN** generated code runs
- **THEN** its interface to APAS is limited to the current preview's test data and it receives no login, publication or deployment credentials

### Requirement: Owner-controlled delivery

The system SHALL allow export of verified source and a runnable app, and require separate explicit action for publishing to an allowed GitHub repository or serving the selected version on the owner's machine.

#### Scenario: Portable app
- **WHEN** the owner downloads a verified revision
- **THEN** they receive runnable files with local persistence, source and instructions, excluding credentials and saved test records

#### Scenario: Draft handoff
- **WHEN** the owner approves a verified revision for a configured repository
- **THEN** publication targets a new branch and draft pull request, never merges, records its outcome and prevents automatic replay after an uncertain write

#### Scenario: Deploy and stop
- **WHEN** the owner starts and later stops a deployment
- **THEN** it serves only the approved code on the selected machine with separate persistent data and access control, then releases its listener
