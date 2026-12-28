## MODIFIED Requirements

### Requirement: The new-tab control creates an interactive agent directly
The new-tab control of a project workspace, "+" in the desktop tab bar and "Add agent" on the mobile-browser session screen, SHALL open the list of interactive providers the project's launch policy allows, with no earlier step. It SHALL offer the "Run on" step where that step applies, and on the desktop the isolated git worktree option. It SHALL NOT ask the person to choose between an interactive agent and an autonomous worker, and SHALL NOT offer autonomous worker creation. Choosing a provider SHALL submit the pane creation request for the selected project session, as before, except that choosing Codex SHALL first ask which Codex login to use when the target machine has a named Codex instance.

#### Scenario: A person presses "+" on the desktop
- **WHEN** a person opens the new-tab control in the desktop tab bar
- **THEN** the allowed interactive providers are listed at once, with the isolated git worktree option
- **AND** no "Interactive agent" or "Autonomous worker" entry is shown

#### Scenario: A person adds an agent on a phone
- **WHEN** a person opens "Add agent" on the mobile-browser session screen
- **THEN** the sheet lists the profiles the project's policy allows at once
- **AND** no step asks for the kind of agent first

#### Scenario: The project runs on several machines
- **WHEN** the new-tab control is opened in a project where the "Run on" step applies
- **THEN** that step is shown in the same menu, and a provider cannot be chosen before a machine is

#### Scenario: A project with no tab
- **WHEN** a person opens the new-tab control in a selected project that has no tab
- **THEN** the same provider list is offered and choosing one creates the project's first tab

#### Scenario: No provider is allowed
- **WHEN** the project's launch policy allows no interactive provider
- **THEN** the control says that no interactive provider is allowed by the project's launch policy

#### Scenario: The machine has named Codex instances
- **WHEN** a person chooses Codex and the target machine reports at least one named Codex instance
- **THEN** the same menu or sheet asks which Codex login to use, with "Default" among the choices
- **AND** the tab is created when a login is chosen

#### Scenario: The machine has no named Codex instance
- **WHEN** a person chooses Codex and the target machine reports none, does not support them, or has not reported yet
- **THEN** the tab is created at once on the machine's Default login
