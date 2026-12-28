## MODIFIED Requirements

### Requirement: Members see only project-scoped usage
An active account SHALL be able to inspect observed usage for projects it owns or belongs to. Cluster membership alone SHALL NOT reveal whole-cluster totals, another member's project usage, provider credential details, or the owner's provider subscription quota. As the one exception, a person who may use the named Codex instances of a machine MAY see the account label and usage limits of those named instances, as `codex-instances` defines. This SHALL NOT include the machine's Default Codex login. Revoked membership SHALL NOT remove access to usage of a project the account still owns or belongs to.

#### Scenario: Member views their project usage
- **WHEN** a cluster member requests usage for a project they own or belong to
- **THEN** the system returns that project's observed counters

#### Scenario: Member requests cluster-wide usage
- **WHEN** a cluster member who is not the owner requests cluster totals or another member's project usage
- **THEN** the system denies the request without revealing aggregate values

#### Scenario: Member views machine readiness
- **WHEN** a member selects a shared machine for an allowed project operation
- **THEN** the system may report provider availability needed for that operation
- **AND** does not expose API keys, credential contents, or owner subscription-quota details

#### Scenario: Member views named Codex instances
- **WHEN** a member opens the list of Codex logins of a machine they may use
- **THEN** each named instance may show its account label and usage limits
- **AND** the Default login shows neither
