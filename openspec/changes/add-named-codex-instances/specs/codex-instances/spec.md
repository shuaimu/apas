## ADDED Requirements

### Requirement: A machine can have several named Codex instances
A machine SHALL be able to hold up to 20 named Codex instances. Each SHALL have its own Codex home with its own login, settings, conversations and runtime database. A name SHALL be 1 to 40 characters after trimming, unique on the machine ignoring case, and not "Default". The machine's existing Codex login SHALL stay available as "Default", and existing Codex tabs SHALL keep using it without migration. An instance SHALL belong to one machine.

#### Scenario: Two instances with different logins
- **WHEN** two instances on a machine are signed in with different accounts and each has a running tab
- **THEN** each tab uses its own instance's login
- **AND** the machine's Default login is unchanged

#### Scenario: Name already taken
- **WHEN** an instance is added or renamed to a name another instance on that machine has in any letter case
- **THEN** the machine refuses and names the reason, and nothing changes

#### Scenario: Existing tabs after the update
- **WHEN** a machine gains named instances and restarts its projects
- **THEN** every Codex tab that existed before runs on the Default login with its conversation

### Requirement: Instances are stored privately on the machine's local disk
Instance directories SHALL be on the machine's local disk, owned by its user, with mode 0700 for directories and 0600 for the files APAS writes. They SHALL NOT be on a network home or in a temporary directory. Machines that share a home directory SHALL NOT share instances. Where no suitable local directory exists, the machine SHALL offer no named instance and SHALL report why.

#### Scenario: Two machines share a home
- **WHEN** two machines with one network home each add an instance with the same name
- **THEN** each machine has its own instance with its own login
- **AND** neither lists the other's

#### Scenario: No private local storage
- **WHEN** a machine's home is on a network disk and no private local directory is provisioned
- **THEN** adding an instance is refused with the reason
- **AND** Default Codex tabs work as before

### Requirement: The server enforces who may act on an instance
The server SHALL decide every request from the requester's access to that machine. Access SHALL mean owning the machine, being an active cluster member permitted to use it, or having runtime access to a session whose host account owns the machine and whose project that machine runs or lists. Only the machine's owner SHALL add, rename or delete instances. A person with access SHALL be able to sign in to a signed-out instance. Only the person who signed in, or the machine's owner, SHALL sign an instance out. Only the person who started a sign-in, or the machine's owner, SHALL cancel it. Hiding a control SHALL NOT be the enforcement.

#### Scenario: A project member adds an instance
- **WHEN** a person who only has a project share sends a request to add an instance on the owner's machine
- **THEN** the server refuses it and nothing reaches the machine

#### Scenario: A third person signs an instance out
- **WHEN** a person with access who neither signed in nor owns the machine asks to sign it out
- **THEN** the server refuses it
- **AND** the instance's tabs keep running

#### Scenario: Someone without access asks
- **WHEN** a person without access to a machine sends any request about its instances
- **THEN** the server answers as it does for a machine that does not exist, and names nothing

### Requirement: Whoever may run tabs on a machine may use its signed-in instances
Starting a tab on a named instance, and typing into one, SHALL be decided by the runtime-access checks that apply to any tab on that machine. APAS SHALL NOT add a rule based on who signed the instance in. Named instances SHALL use the existing Codex terminal launch profile and SHALL NOT add a launch profile or tab type.

#### Scenario: Using a login someone else signed in
- **WHEN** a person who may run tabs on a machine creates a Codex tab on an instance another person signed in
- **THEN** the tab starts on that instance

#### Scenario: A project with a saved allowlist
- **WHEN** a project's allowlist contains the Codex terminal profile and was saved before named instances existed
- **THEN** tabs on named instances can be created in it without a policy change

### Requirement: Instance names and accounts stay with people who have access to the machine
The server SHALL send an instance's name, account label, limits and the person who signed in only to people with access to that machine. What a tab carries to everyone who may read a project SHALL be an opaque id. Tab labels that APAS generates, status texts, audit records and logs SHALL NOT contain an instance's name or account label. When access ends, the server SHALL tell the person's connected viewers to drop what they had.

#### Scenario: A reader of a project without runtime access
- **WHEN** a person can read a project's conversations but may not use the machine its tab runs on
- **THEN** the tab appears as a Codex tab, without the instance's name or account

#### Scenario: Another machine of the same owner
- **WHEN** a project member asks for the instances of a machine of the project's owner that does not run or list that project
- **THEN** the server reveals nothing about them

### Requirement: The person is told what a sign-in means before it starts
Before a sign-in starts, the interface SHALL tell the person that the login is stored on that machine, that its owner and the agents there can read it, that everyone who may run tabs there can spend its quota, that those people see the account's email, plan and limits, and that OpenAI's terms restrict sharing an account. The request SHALL carry the version of the notice that was shown, and the server SHALL refuse a version other than the current one. APAS SHALL NOT claim that instances are isolated from each other.

#### Scenario: Signing in
- **WHEN** a person chooses to sign in to an instance
- **THEN** the notice is shown first, and no code is requested until the person confirms it

#### Scenario: An outdated page
- **WHEN** a page that shows an earlier version of the notice sends a sign-in request
- **THEN** the server refuses and asks the person to reload

### Requirement: Sign-in uses a one-time code finished on the person's own device
APAS SHALL start Codex's device-code sign-in on the machine and show OpenAI's link and the one-time code only to the person who asked. The code SHALL be available to that person again after a reconnect until it expires or is used. APAS SHALL accept only a link on OpenAI's sign-in host. One sign-in at a time SHALL be under way for an instance. The daemon SHALL record the APAS account the server names as the person who signed in.

#### Scenario: Finishing on a phone
- **WHEN** a person requests a code on a phone, and the page loses its connection while they enter the code at OpenAI
- **THEN** on return the page shows the code again, or that the instance is signed in by them

#### Scenario: Another person is looking
- **WHEN** a sign-in is under way and another person with access opens the list
- **THEN** they see that someone is signing in, without the code or the link

#### Scenario: The code expires
- **WHEN** nobody enters the code within its lifetime
- **THEN** the instance is signed out as before, and the person is told to get a new code

#### Scenario: Codex on the machine is too old
- **WHEN** the machine's Codex does not know the sign-in request
- **THEN** the person is told to update Codex on that machine

#### Scenario: The server restarts during a sign-in
- **WHEN** the server restarts while a person's sign-in is under way
- **THEN** its code is not shown again, the sign-in is cancelled, and the person can start another

### Requirement: The server verifies who signed in
The server SHALL NOT rely on a machine's word about a person. It SHALL show a sign-in under way as a person's own, with its code, only when it passed on that person's request for that instance and the machine did not refuse it. It SHALL ask the machine to cancel any other sign-in. It SHALL name a person as the one who signed in only when a request of theirs completed, or, for a login or a sign-in under way that is in a machine's first list of instances after the server started, when that person has access to the machine. A report that the machine cannot use its instances, and an empty list, SHALL NOT count as that first list. What the server knows about who signed in SHALL NOT be lost because a machine cannot use its instances for a while or leaves an instance out of a list, and SHALL end when the instance is reported signed out or is deleted. It SHALL write one audit record for each completed sign-in, and none for a login it did not see completed. It SHALL limit the length of every text it accepts from a machine.

#### Scenario: A machine reports a sign-in the person did not start
- **WHEN** a machine reports a sign-in under way, with a code, in the name of a person who did not ask for it
- **THEN** that person is shown no code and no sign-in of their own
- **AND** the server asks the machine to cancel it

#### Scenario: A machine names a person who did not sign in
- **WHEN** a machine reports a login in the name of a person whose sign-in the server did not see
- **THEN** no email is shown for it and no sign-in is recorded in the audit history

#### Scenario: A login from before a server restart
- **WHEN** the server restarts and a machine reports the login of a person who still has access to it
- **THEN** the login is shown as theirs, and no new sign-in is recorded

#### Scenario: The machine's storage is not in order for a while
- **WHEN** a machine reports that it cannot use its instances, and later reports the list with a person's login again
- **THEN** the login is shown as theirs and they can sign it out
- **AND** if they lost access meanwhile, it is signed out and the audit record names them

#### Scenario: A machine tries to start over
- **WHEN** a machine that has reported its instances reports none, or that it cannot use them, or registers again, and then names a person whose sign-in the server did not see
- **THEN** nobody is named for that login

#### Scenario: A sign-in completes while the restarted server cancels it
- **WHEN** a sign-in was under way in the machine's first list after the server started, and completes before the machine cancels it
- **THEN** the login is shown as that person's if they have access to the machine

### Requirement: The login never reaches the APAS server
The daemon SHALL NOT send any access token, refresh token or credential file to the server, and SHALL NOT log one. The server SHALL keep a one-time code in memory only, SHALL send it only to the person who started that sign-in, and SHALL NOT log it. APAS SHALL NOT offer a sign-in that sends an API key or token through the server. The server SHALL keep no record of instances on disk except audit records.

#### Scenario: A completed sign-in
- **WHEN** a sign-in completes
- **THEN** the machine reports the state, the account label and the limits, and no credential

#### Scenario: Server storage after a sign-in
- **WHEN** the server's database, message files and logs are searched after a sign-in
- **THEN** they contain no code, link, token, instance name or account email from it

### Requirement: A tab keeps its instance and never falls back to Default
A new Codex tab SHALL record the chosen instance, and SHALL keep it across agent reboots, project restarts and daemon replacement. Switching the tab to another provider SHALL clear it. If the instance is signed out or not on the machine, the tab SHALL NOT start, SHALL say why, and SHALL NOT run on the Default login. The server SHALL refuse a tab with an instance on a machine whose CLI does not support instances.

#### Scenario: The instance is signed out
- **WHEN** a project starts and one of its tabs uses a signed-out instance
- **THEN** that tab is shown as stopped with the reason, and the other tabs start
- **AND** no Codex process runs for it

#### Scenario: Rebooting after a new sign-in
- **WHEN** the instance is signed in again and the tab's agent is rebooted
- **THEN** the tab resumes its conversation on that instance

#### Scenario: The machine runs an older CLI
- **WHEN** a tab with an instance is requested on such a machine
- **THEN** the server refuses it, names the machine and says to reboot it to update

### Requirement: Conversations and limits follow the tab's instance
APAS SHALL read a tab's conversation from its own instance's Codex home, and SHALL show the limits of that instance for it. A tab on a named instance SHALL NOT be shown the Default login's limits, and SHALL NOT cause the Default login's limits to be reported. A failure to read one Codex home SHALL NOT stop conversation capture for tabs on another.

#### Scenario: Default and named tabs in one directory
- **WHEN** a Default tab and a named instance's tab work in the same project directory
- **THEN** each conversation shows only its own tab's turns

#### Scenario: One login reaches its limit
- **WHEN** a named instance's limit is used up
- **THEN** its tabs are shown as limited and Default tabs are not

### Requirement: Signing out ends the instance's use on the machine
Signing out SHALL stop new tabs on the instance, end its running tabs in every project on that machine, ask Codex to log out, and make sure the stored login is gone, in that order. The tabs and their history SHALL remain. The confirmation SHALL name the number of running tabs. If the stored login cannot be removed, APAS SHALL say so and SHALL NOT show the instance as signed out. Once a sign-out is accepted it SHALL be finished also if the machine's daemon ends before it is done, and no tab SHALL start on the instance meanwhile. The same SHALL hold for a delete. A login that Codex itself logged out SHALL be signed out in the same way, so a logout in one tab ends the others. That SHALL need a proof: the login's file does not exist in several checks in a row, and Codex says that nobody is signed in.

#### Scenario: Tabs are running
- **WHEN** a permitted person confirms signing out an instance with two running tabs
- **THEN** both stop with a status that says the instance is signed out
- **AND** the stored login is gone from the machine

#### Scenario: The daemon ends during a sign-out
- **WHEN** the daemon is replaced or fails after a sign-out was accepted and before the login is gone
- **THEN** the next daemon starts no tab on the instance and removes the login

#### Scenario: Somebody logs out inside a tab
- **WHEN** Codex's own `/logout` in one tab removes the login of an instance that other tabs use
- **THEN** every tab on the instance ends with the same status as after a sign-out through APAS, within about half a minute
- **AND** the person is no longer shown, and the login can come back only by a sign-in through APAS

#### Scenario: The login's file is missing or unreadable for another reason
- **WHEN** Codex renews the login, its file is empty or unreadable, its directory cannot be reached, or Codex does not say that nobody is signed in
- **THEN** no tab ends, and the person who signed in stays

#### Scenario: Access ends after a logout inside a tab
- **WHEN** a person loses access right after their login disappeared, while another tab still runs on it
- **THEN** that tab ends too, and none starts

#### Scenario: Something that still runs stores the login again
- **WHEN** a login appears on an instance after a sign-out, and nobody signed in to it through APAS since
- **THEN** no tab starts on it, it is not shown as signed in, and it is removed, also after the daemon was replaced

#### Scenario: The earlier login is stored over a new one
- **WHEN** the login of an account that was signed out through APAS replaces the login of a person who signed in later
- **THEN** the instance is signed out and that person is told to sign in again

#### Scenario: Codex cannot say whose login it is
- **WHEN** the stored login's file changed and Codex does not answer whose login it is
- **THEN** the person who signed in stays, running tabs keep running, and Codex is asked again until it answers

#### Scenario: The directory was opened to others
- **WHEN** somebody made an instance's directory readable to others
- **THEN** no tab starts on it, and its person and a sign-out still work as before

### Requirement: Deleting an instance removes its login and directory
Deleting SHALL do what signing out does and then remove the instance's directory. A process that still runs on it SHALL NOT be able to store a login there again. Its tabs SHALL remain as stopped tabs with readable history that can be closed but not started. The interface SHALL NOT claim that the history kept by APAS is deleted.

#### Scenario: Deleted while a tab runs
- **WHEN** the machine's owner confirms deleting an instance that a running tab uses
- **THEN** the tab stops and says that its instance no longer exists on this machine
- **AND** its conversation in APAS stays readable

### Requirement: A login is signed out when its person loses access
When the person who signed in has no route left to the machine, or when their account is suspended, APAS SHALL sign that login out and cancel a sign-in they have under way. A route SHALL mean owning the machine, being an active cluster member permitted to use it, or having a role in an active project of the machine's owner that is on that machine, running or not. It SHALL do so at once when the machine is connected, and otherwise when the machine next registers. A machine or project that is only stopped or offline SHALL NOT end a login. A failed check SHALL change nothing, and a failure elsewhere in the request that ended the access SHALL NOT prevent the sign-out.

#### Scenario: A project share is revoked
- **WHEN** a person's only access to a machine was a project share, and it is revoked while their login is on that connected machine
- **THEN** the login is signed out there and its tabs stop

#### Scenario: The machine is offline at that moment
- **WHEN** the same happens while the machine is offline
- **THEN** the login is signed out when the machine registers again

#### Scenario: Other access remains
- **WHEN** a person has shares in two projects on a machine and one of them is revoked
- **THEN** their login there stays signed in

#### Scenario: What remains is on another machine
- **WHEN** a person's last project on a machine is no longer shared with them, and they still have a project of the same owner on another machine
- **THEN** their login on the first machine is signed out

#### Scenario: The project is suspended
- **WHEN** a person's only route to a machine is a project, and that project is suspended
- **THEN** their login there is signed out

#### Scenario: The project is closed
- **WHEN** the project that gives a person access to a machine is closed, or the machine is offline
- **THEN** their login stays signed in

### Requirement: Requests about instances are answered once and never repeated
Each request SHALL be answered to the requesting connection as accepted, refused with a reason, or not confirmed. APAS SHALL NOT send a request again by itself. A machine that is offline SHALL keep its last known list, marked offline, and changes to it SHALL be refused.

#### Scenario: The machine disconnects
- **WHEN** the machine disconnects before it answers a request
- **THEN** the person is told that the change is not confirmed, and nothing is resent

### Requirement: Older versions keep today's behaviour
Named instances SHALL depend on `codex_instances_v1`, negotiated separately with the machine's daemon, the project's CLI and the viewer. A peer without it SHALL receive no new frame. A machine without it SHALL offer only its Default login.

#### Scenario: An older viewer
- **WHEN** a web or native client without the capability is connected
- **THEN** it receives no frame of this feature, keeps its connection, and creates Codex tabs on the Default login

#### Scenario: A newer daemon and an older server
- **WHEN** a daemon registers with a server that does not echo the capability
- **THEN** it sends no frame of this feature
