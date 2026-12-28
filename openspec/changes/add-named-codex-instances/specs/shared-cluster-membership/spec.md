## MODIFIED Requirements

### Requirement: Cluster ownership and membership are distinct roles
The account that owns the virtual cluster SHALL be its sole cluster owner. An account SHALL continue to own its own virtual cluster and MAY at the same time be a member of several other clusters. A cluster member SHALL be permitted only the shared-machine discovery, project provisioning, and project-scoped runtime operations defined for members, and the use of named Codex instances defined in `codex-instances`, on the machines the membership permits. Membership SHALL NOT permit machine reboot, provider credential inspection or mutation, cluster membership administration, cluster default policy mutation, cluster-wide audit access, cluster-wide usage access, or administration of unrelated hosted projects. As the one exception to provider credential mutation, a member MAY sign in to a signed-out named Codex instance with their own account and MAY sign out a login they signed in. Cluster membership SHALL NOT create project membership or expose projects belonging to other cluster members.

#### Scenario: Owner reviews members
- **WHEN** the cluster owner opens cluster membership administration
- **THEN** the system lists active members with their machine access and default launch profile

#### Scenario: Member attempts an owner-only action
- **WHEN** a cluster member attempts to reboot a shared daemon, change its provider credentials, change cluster policy, or inspect cluster-wide administration data
- **THEN** the system denies the operation
- **AND** does not reveal stored credentials or unrelated project data

#### Scenario: Member signs in to a named Codex instance
- **WHEN** a member signs in with their own account to a signed-out named Codex instance on a machine the membership permits
- **THEN** the system allows it
- **AND** the machine's Default Codex login is unchanged

#### Scenario: Membership is not project access
- **WHEN** a member requests content from another member's project that they neither own nor belong to
- **THEN** the system denies project access
