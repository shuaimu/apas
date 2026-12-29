use dashmap::DashMap;
use shared::{
    CliClientInfo, CliClientStatus, DeepseekBackendInfo, MachineInfo, MachineProjectInfo,
    MachineWithProjects, PaneConfig, PaneType, ProjectAccessChange, Provider, ServerToCli,
    ServerToDaemon, ServerToWeb, TerminalLifecycle, UsageLimits,
};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

pub mod autopilot;
pub mod autopilot_prompts;
pub(crate) mod codex_instances;
pub(crate) mod codex_people;
pub mod instances;
pub(crate) mod load;
mod local_projects;
pub mod open_state;
pub mod pane_launches;
pub(crate) use autopilot::AutopilotReceipt;
pub use instances::{
    AttachOutcome, CliRouteOutcome, InboundPaneVerdict, InstanceAttachment, InstanceDetach,
    SessionLeave,
};
pub(crate) use local_projects::PendingLocalProjectRegistration;

pub(crate) fn normalize_machine_hostname(raw: &str) -> String {
    raw.trim().to_ascii_lowercase()
}

pub(crate) fn normalize_project_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed == "/" {
        return "/".to_string();
    }
    trimmed.trim_end_matches('/').to_string()
}

fn normalize_optional_string(raw: Option<String>) -> Option<String> {
    raw.and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn merge_deepseek_backend(
    existing: Option<DeepseekBackendInfo>,
    incoming: Option<DeepseekBackendInfo>,
) -> Option<DeepseekBackendInfo> {
    match (existing, incoming) {
        (None, None) => None,
        (Some(existing), None) => Some(existing),
        (None, Some(mut incoming)) => {
            incoming.api_base_url = normalize_optional_string(incoming.api_base_url);
            incoming.api_key = normalize_optional_string(incoming.api_key);
            incoming.api_key_configured = incoming.api_key.is_some() || incoming.api_key_configured;
            Some(incoming)
        }
        (Some(existing), Some(mut incoming)) => {
            incoming.api_base_url = normalize_optional_string(incoming.api_base_url)
                .or_else(|| normalize_optional_string(existing.api_base_url));

            let incoming_key = normalize_optional_string(incoming.api_key);
            incoming.api_key = incoming_key.or_else(|| {
                if incoming.api_key_configured {
                    normalize_optional_string(existing.api_key)
                } else {
                    None
                }
            });
            incoming.api_key_configured = incoming.api_key.is_some() || incoming.api_key_configured;
            Some(incoming)
        }
    }
}

/// Manages active sessions and routes messages between web and CLI clients
pub struct SessionManager {
    /// Map of session ID -> session state
    sessions: DashMap<Uuid, SessionState>,
    /// Map of CLI client ID -> sender to CLI
    cli_senders: DashMap<Uuid, mpsc::Sender<ServerToCli>>,
    /// Map of web connection ID -> sender to web
    web_senders: DashMap<Uuid, mpsc::Sender<ServerToWeb>>,
    /// Map of web connection ID -> authenticated user ID
    web_users: DashMap<Uuid, Uuid>,
    /// Map of CLI client ID -> list of session IDs
    cli_sessions: DashMap<Uuid, Vec<Uuid>>,
    /// Map of CLI client ID -> user ID (owner)
    cli_users: DashMap<Uuid, Uuid>,
    /// Map of CLI client ID -> reported CLI version
    cli_versions: DashMap<Uuid, String>,
    /// Protocol capabilities negotiated by each connected CLI.
    cli_capabilities: DashMap<Uuid, HashSet<String>>,
    /// Stable project identity for each live session, populated from
    /// `CliToServer::SessionStart` and used for lifecycle/policy fan-out.
    session_projects: DashMap<Uuid, String>,
    /// Map of (CLI client ID, provider) -> latest usage limits
    cli_usage_limits: DashMap<(Uuid, Provider), UsageLimits>,
    /// Map of machine ID -> sender to daemon
    daemon_senders: DashMap<Uuid, mpsc::Sender<ServerToDaemon>>,
    /// Map of machine ID -> user ID (owner)
    daemon_users: DashMap<Uuid, Uuid>,
    /// Protocol capabilities negotiated by each connected daemon.
    daemon_capabilities: DashMap<Uuid, HashSet<String>>,
    /// Correlated daemon acknowledgements used to make project deletion wait
    /// for host-local pane-runtime cleanup.
    daemon_stop_waiters: DashMap<Uuid, oneshot::Sender<(String, bool, usize, Option<String>)>>,
    /// Volatile, connection-bound local registration requests. Daemon wire IDs
    /// are generated here rather than trusting browser correlation IDs.
    local_project_requests: DashMap<String, PendingLocalProjectRegistration>,
    /// Protocol capabilities negotiated by each authenticated web socket.
    web_capabilities: DashMap<Uuid, HashSet<String>>,
    /// Map of machine ID -> machine metadata
    machine_infos: DashMap<Uuid, MachineInfo>,
    /// Map of machine ID -> project list
    machine_projects: DashMap<Uuid, Vec<MachineProjectInfo>>,
    /// DB-authoritative navigation preferences, scoped by cluster owner.
    /// Separate from raw inventory so untrusted heartbeat fields cannot replace them.
    project_machine_preferences: DashMap<Uuid, HashMap<String, Uuid>>,
    /// Cached shared-project access refs per user. Populated when the web
    /// layer computes accessible machines (e.g., on `ListMachines`). Used by
    /// the heartbeat-driven `broadcast_machines_update_for_user` so pushed
    /// updates include shared machines too — without it, the broadcast would
    /// only return owner machines and shared entries (like a teammate's
    /// daemon) would visibly disappear between user-initiated refreshes.
    shared_project_refs: DashMap<Uuid, (HashSet<(String, String)>, HashSet<String>)>,
    /// Last DB-authorized shared-cluster projection per viewer. Values map a
    /// cluster-owner machine to the exact project IDs visible to that member;
    /// an empty set still exposes the redacted machine as a provisioning
    /// target. HTTP revocation clears this cache immediately.
    shared_cluster_machine_access: DashMap<Uuid, HashMap<Uuid, HashSet<String>>>,
    /// Recently stored web-input ids per session: (client_msg_id, created_at).
    /// Idempotency guard — the web client retransmits unacked inputs (3s
    /// retry + reconnect replay), and without this each retransmit was
    /// stored and displayed as a fresh message. Bounded ring per session.
    recent_input_ids: DashMap<Uuid, VecDeque<(String, String)>>,
    /// User turns accepted through `terminal_conversation_input` are echoed
    /// immediately, then observed a second time when the CLI tails the
    /// provider transcript. Keep a short, one-shot correlation queue so the
    /// transcript copy can be consumed without hiding genuine input typed
    /// directly into the terminal.
    pending_terminal_transcript_echoes:
        DashMap<(Uuid, u32), VecDeque<PendingTerminalTranscriptEcho>>,
    /// Server-authoritative unresolved decisions keyed by the CLI tool id.
    /// Removal is the atomic first-response claim shared by web and mobile.
    pending_decisions: DashMap<(Uuid, String), PendingDecision>,
    /// One native answer acceptance waiter per pane, removed on receipt,
    /// disconnect, or the bounded web-handler timeout.
    omp_answer_waiters: DashMap<(Uuid, u32), OmpAnswerWaiter>,
    /// Request ids of each account's recent autopilot requests, so a repeated
    /// copy of one has no further effect. Bounded per account.
    autopilot_request_ids: DashMap<Uuid, VecDeque<String>>,
    /// Autopilot requests forwarded to a tab's instance whose receipt has not
    /// arrived, by session, pane and request id. Removed on receipt, on
    /// disconnect, or when the requester stops waiting.
    autopilot_waiters: DashMap<(Uuid, u32, String), autopilot::AutopilotWaiter>,
    /// Changes to a session's saved autopilot prompts forwarded to its
    /// primary instance whose receipt has not arrived, by session and request
    /// id. Removed on receipt, on disconnect, or when the requester stops
    /// waiting.
    autopilot_prompts_waiters:
        DashMap<(Uuid, String), autopilot_prompts::AutopilotPromptsWaiter>,
    /// Per-user mobile mutation request state. A retry with the same opaque
    /// request id either observes the retained acknowledgement or waits for
    /// the original in-flight operation; it never applies the action twice.
    mutation_requests: DashMap<(Uuid, String), MutationRequestState>,
    /// Bounded completion order used to evict old acknowledgement results.
    mutation_request_order: DashMap<Uuid, VecDeque<String>>,
    /// Bounded correlated CLI lifecycle requests. Entries are volatile: a
    /// server restart never manufactures a reboot/reconnect success.
    lifecycle_requests: DashMap<Uuid, LifecycleRequestState>,
    lifecycle_request_order: Mutex<VecDeque<Uuid>>,
    /// Latest preservation inventory per session and instance machine, the
    /// most recently reported last. Each instance has its own hosting
    /// capability and panes, so one inventory per session would flip to
    /// whichever instance reported last.
    lifecycle_inventories: DashMap<Uuid, Vec<(Option<Uuid>, shared::CliLifecycleInventory)>>,
    /// A pane reboot is implemented by the CLI as a close followed by an add.
    /// Keep the logical pane (and its web-defined position) present while that
    /// short replacement is in flight so clients never observe the internal
    /// close as a real removal.
    pending_pane_reboots: DashMap<(Uuid, u32), PendingPaneReboot>,
    /// Raw pty presentation and lifecycle per (session, pane) for
    /// `PaneKind::Terminal` panes. In memory only and deliberately never
    /// persisted: these are ANSI byte streams, not chat records, and writing
    /// them to `messages.jsonl` would corrupt the message store.
    terminal_states: DashMap<(Uuid, u32), TerminalStateEntry>,
    /// Machines' instances being started for the new panes waiting on them.
    /// Never taken while a `sessions` guard is held: it reads `sessions`
    /// itself.
    instance_starts: Mutex<pane_launches::InstanceStarts>,
    /// The per-project open-state locks, each machine's last start or stop
    /// outcome, and what each machine's part is derived from and viewers
    /// were last told; see `open_state.rs`.
    open_state: open_state::OpenStateRuntime,
    /// Each machine's last report of its named Codex instances, the changes
    /// waiting for a daemon's answer, and who was shown what; see
    /// `codex_instances.rs`. Never persisted: a report can hold a one-time
    /// sign-in code.
    codex_instances: codex_instances::CodexInstancesRuntime,
    pane_launch_timing: Mutex<pane_launches::PaneLaunchTiming>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingDecision {
    pub pane_id: Option<u32>,
    pub kind: shared::MutationKind,
}

/// [`SessionManager::forget_machine_panes`] refused: an attached instance
/// still runs the machine's tabs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgetRefused {
    /// The host of that instance.
    pub hostname: Option<String>,
}

struct OmpAnswerWaiter {
    cli_id: Uuid,
    tool_use_id: String,
    request_id: String,
    sender: oneshot::Sender<OmpAnswerReceipt>,
}

#[derive(Debug)]
pub(crate) struct OmpAnswerReceipt {
    pub accepted: bool,
    pub pending: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub(crate) struct PendingTerminalTranscriptEcho {
    text: String,
    pub client_msg_id: Option<String>,
    registered_at: Instant,
}

#[derive(Debug, Clone)]
struct PendingPaneReboot {
    pane: PaneConfig,
    original_index: usize,
    registered_at: Instant,
}

const PENDING_PANE_REBOOT_TTL: Duration = Duration::from_secs(30);
const TERMINAL_TRANSCRIPT_ECHO_TTL: Duration = Duration::from_secs(120);
const MAX_PENDING_TERMINAL_TRANSCRIPT_ECHOES: usize = 64;

#[derive(Debug, Clone)]
enum MutationRequestState {
    Pending,
    Complete(ServerToWeb),
}

#[derive(Debug, Clone)]
pub struct LifecycleRequestState {
    pub request_id: Uuid,
    pub session_id: Uuid,
    pub user_id: Uuid,
    pub operation: shared::CliLifecycleOperation,
    pub phase: shared::CliLifecyclePhase,
    pub message: Option<String>,
    pub inventory: Option<shared::CliLifecycleInventory>,
    /// The instance the request is for: the machine it was sent to when the
    /// sender recorded one, else the machine of the first instance that
    /// reported progress. `None` for an instance that reported no machine.
    pub machine_id: Option<Uuid>,
    pub created_at: Instant,
    pub updated_at: Instant,
}

impl LifecycleRequestState {
    pub fn message(&self) -> ServerToWeb {
        ServerToWeb::CliLifecycleStatus {
            session_id: self.session_id,
            request_id: self.request_id,
            operation: self.operation,
            phase: self.phase,
            message: self.message.clone(),
            inventory: self.inventory.clone(),
            machine_id: self.machine_id,
        }
    }
}

#[derive(Debug, Clone)]
pub enum LifecycleRequestClaim {
    New,
    InFlight(LifecycleRequestState),
    Replay(LifecycleRequestState),
    Conflict,
}

const MAX_LIFECYCLE_REQUESTS: usize = 256;
pub const LIFECYCLE_REQUEST_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Clone)]
pub enum MutationRequestClaim {
    New,
    InFlight,
    Replay(ServerToWeb),
}

/// Bounded rolling window and last authoritative lifecycle for a terminal.
///
/// Replayed verbatim when a web client attaches, which is why it stores
/// raw bytes rather than decoded text — re-encoding would have to
/// interpret escape sequences, and interpreting them correctly is the
/// emulator's job, not the broker's.
#[derive(Debug, Default)]
pub struct TerminalStateEntry {
    buf: VecDeque<u8>,
    /// Sequence of the newest chunk in `buf`.
    seq: u64,
    has_output: bool,
    /// True once the cap has forced us to drop bytes off the front, which
    /// means a replay can start mid-escape-sequence.
    truncated: bool,
    instance_id: Option<Uuid>,
    lifecycle: TerminalLifecycle,
    status: Option<String>,
    runtime: Option<shared::TerminalRuntimeReconciliation>,
    /// The CLI whose state report this entry last accepted. A disconnect
    /// marks only the departing instance's terminals, including one whose
    /// pane its roster report has not listed yet.
    reporter: Option<Uuid>,
}

/// Immutable terminal state returned to attach handlers and lifecycle fans.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSnapshotState {
    pub bytes: Vec<u8>,
    pub seq: u64,
    pub truncated: bool,
    pub instance_id: Option<Uuid>,
    pub lifecycle: TerminalLifecycle,
    pub status: Option<String>,
    pub runtime: Option<shared::TerminalRuntimeReconciliation>,
}

impl TerminalStateEntry {
    fn snapshot(&self) -> TerminalSnapshotState {
        TerminalSnapshotState {
            bytes: self.buf.iter().copied().collect(),
            seq: self.seq,
            truncated: self.truncated,
            instance_id: self.instance_id,
            lifecycle: self.lifecycle,
            status: self.status.clone(),
            runtime: self.runtime.clone(),
        }
    }

    fn replace_instance(&mut self, instance_id: Uuid) {
        self.buf.clear();
        self.seq = 0;
        self.has_output = false;
        self.truncated = false;
        self.instance_id = Some(instance_id);
        self.lifecycle = TerminalLifecycle::Unknown;
        self.status = None;
        self.runtime = None;
    }
}

/// Scrollback retained per terminal pane. A full-screen TUI repaint is a
/// few KB, so this holds a healthy number of frames while capping the
/// worst case at a few MB across a large fleet of panes.
const TERMINAL_SCROLLBACK_MAX_BYTES: usize = 256 * 1024;

#[derive(Debug)]
pub struct SessionState {
    pub session_id: Uuid,
    pub user_id: Uuid,
    /// The primary instance's CLI, kept in step with `instances` for readers
    /// that predate several instances.
    pub cli_client_id: Option<Uuid>,
    /// All web clients currently viewing this session
    pub web_connection_ids: Vec<Uuid>,
    pub is_paused: bool,
    /// Cached pane configurations (last PaneList from CLI)
    pub panes: Vec<PaneConfig>,
    /// Latest pane status per pane_id (e.g., "thinking") so we can replay to
    /// re-attaching web clients — otherwise the indicator vanishes on tab
    /// switch until the CLI next reports status.
    pub pane_statuses: HashMap<u32, (PaneType, String)>,
    /// When each currently idle pane most recently transitioned out of a
    /// working status. Kept separately because an absent pane status means
    /// idle, while the timestamp is needed to rank idle panes by recency.
    pub pane_idle_since: HashMap<u32, String>,
    /// The autopilot state each OMP terminal tab's instance last reported.
    /// In memory only, and pruned wherever `pane_statuses` is: a tab's
    /// autopilot lives in its OMP session, and its instance reports it again
    /// after every registration.
    pub pane_autopilot: HashMap<u32, autopilot::PaneAutopilotReport>,
    /// The project's saved autopilot prompts as the primary instance last
    /// reported them, kept when it leaves. In memory only; see
    /// `autopilot_prompts`.
    pub autopilot_prompts: Option<autopilot_prompts::AutopilotPromptsView>,
    /// Each attached instance's last report of the saved prompts, by its
    /// connection, so the next primary's list is shown at once on a
    /// handover. Dropped with its instance.
    pub autopilot_prompts_reports: HashMap<Uuid, autopilot_prompts::AutopilotPromptsView>,
    /// Cached project_goal.md content (last `ProjectGoalChanged` from CLI).
    /// Replayed to newly-attaching web clients so a hard-refresh doesn't
    /// leave the Project goal textbox empty until the next file change.
    pub project_goal: Option<String>,
    /// Working directory of the primary instance
    pub working_dir: Option<String>,
    /// Hostname of the primary instance
    pub hostname: Option<String>,
    /// Stable daemon identity of the primary instance. Standalone and older
    /// CLIs leave this absent.
    pub machine_id: Option<Uuid>,
    /// The project instances attached to this session, earliest first, at
    /// most one per machine. The first is the primary: it supplies the
    /// single-valued fields above and receives every control that names no
    /// machine.
    pub instances: Vec<InstanceAttachment>,
    /// `panes` holds the project's roster: seeded from `panes.json`, reported
    /// by an instance, or set by a web change. Until then an empty `panes`
    /// only means "not loaded", and merging one instance's report into it
    /// would drop every other machine's tabs. An unseeded roster is never
    /// saved.
    pub roster_seeded: bool,
    /// The last read of `panes.json` failed, and none has succeeded since.
    /// The file may hold tabs nothing else knows, such as a stopped
    /// machine's, so reports still merge into `panes` for viewers to see but
    /// do not seed it: nothing saves over the file, and the next load reads
    /// it again.
    pub roster_unreadable: bool,
    /// Ids handed to new panes that their instance has not reported yet. New
    /// ids are allocated against these as well as `panes`, under this
    /// session's lock, so concurrent adds never draw the same id.
    pub pane_reservations: HashMap<u32, pane_launches::PaneIdReservation>,
    /// Ids of tabs that left the roster while a machine may still hold them,
    /// each with the machine it was tagged for (`None` for an untagged tab);
    /// see [`crate::storage::ForgottenPane`]. New ids avoid these, so a tab
    /// that comes back never meets a newer tab with its id.
    pub forgotten_panes: HashMap<u32, Option<Uuid>>,
    /// `forgotten_panes` includes what `forgotten-panes.json` holds. Until
    /// then the set is not saved, which would drop the ids on disk.
    pub forgotten_panes_loaded: bool,
}

impl SessionState {
    fn empty(session_id: Uuid, user_id: Uuid) -> Self {
        Self {
            session_id,
            user_id,
            cli_client_id: None,
            web_connection_ids: Vec::new(),
            is_paused: false,
            panes: Vec::new(),
            pane_statuses: HashMap::new(),
            pane_idle_since: HashMap::new(),
            pane_autopilot: HashMap::new(),
            autopilot_prompts: None,
            autopilot_prompts_reports: HashMap::new(),
            project_goal: None,
            working_dir: None,
            hostname: None,
            machine_id: None,
            instances: Vec::new(),
            roster_seeded: false,
            roster_unreadable: false,
            pane_reservations: HashMap::new(),
            forgotten_panes: HashMap::new(),
            forgotten_panes_loaded: false,
        }
    }

    /// Replace the whole roster, dropping the statuses of panes that are gone
    /// and starting new idle panes' idle time now. The roster is then the
    /// project's, seeded and no longer waiting on an unreadable `panes.json`.
    fn replace_roster(&mut self, panes: Vec<PaneConfig>) {
        let observed_at = chrono::Utc::now().to_rfc3339();
        let pane_ids = panes
            .iter()
            .map(|pane| pane.pane_id)
            .collect::<HashSet<_>>();
        self.pane_idle_since
            .retain(|pane_id, _| pane_ids.contains(pane_id));
        // Drop status for panes that are gone. A closed pane's cached
        // "Working…" otherwise outlives it, so a project whose last pane
        // was closed keeps reporting work in project lists, waiting-agent
        // lists and pane summaries with no pane to attribute it to.
        self.pane_statuses
            .retain(|pane_id, _| pane_ids.contains(pane_id));
        self.pane_autopilot
            .retain(|pane_id, _| pane_ids.contains(pane_id));
        for pane in &panes {
            if !self.pane_statuses.contains_key(&pane.pane_id) {
                self.pane_idle_since
                    .entry(pane.pane_id)
                    .or_insert_with(|| observed_at.clone());
            }
        }
        self.panes = panes;
        self.roster_seeded = true;
        self.roster_unreadable = false;
    }
}

impl SessionManager {
    pub fn new() -> Self {
        Self {
            sessions: DashMap::new(),
            cli_senders: DashMap::new(),
            web_senders: DashMap::new(),
            web_users: DashMap::new(),
            cli_sessions: DashMap::new(),
            cli_users: DashMap::new(),
            cli_versions: DashMap::new(),
            cli_capabilities: DashMap::new(),
            session_projects: DashMap::new(),
            cli_usage_limits: DashMap::new(),
            daemon_senders: DashMap::new(),
            daemon_users: DashMap::new(),
            daemon_capabilities: DashMap::new(),
            daemon_stop_waiters: DashMap::new(),
            local_project_requests: DashMap::new(),
            web_capabilities: DashMap::new(),
            machine_infos: DashMap::new(),
            machine_projects: DashMap::new(),
            project_machine_preferences: DashMap::new(),
            shared_project_refs: DashMap::new(),
            shared_cluster_machine_access: DashMap::new(),
            recent_input_ids: DashMap::new(),
            pending_terminal_transcript_echoes: DashMap::new(),
            pending_decisions: DashMap::new(),
            omp_answer_waiters: DashMap::new(),
            autopilot_request_ids: DashMap::new(),
            autopilot_waiters: DashMap::new(),
            autopilot_prompts_waiters: DashMap::new(),
            mutation_requests: DashMap::new(),
            mutation_request_order: DashMap::new(),
            lifecycle_requests: DashMap::new(),
            lifecycle_request_order: Mutex::new(VecDeque::new()),
            lifecycle_inventories: DashMap::new(),
            pending_pane_reboots: DashMap::new(),
            terminal_states: DashMap::new(),
            instance_starts: Mutex::new(Default::default()),
            open_state: Default::default(),
            codex_instances: Default::default(),
            pane_launch_timing: Mutex::new(Default::default()),
        }
    }

    /// Append a terminal chunk to the pane's scrollback ring, evicting
    /// from the front once the cap is reached. Returns false for an event
    /// belonging to a replaced terminal generation.
    pub fn append_terminal_output(
        &self,
        session_id: &Uuid,
        pane_id: u32,
        instance_id: Option<Uuid>,
        bytes: &[u8],
        seq: u64,
    ) -> bool {
        let mut entry = self
            .terminal_states
            .entry((*session_id, pane_id))
            .or_default();

        match (entry.instance_id, instance_id) {
            (Some(current), Some(incoming)) if current != incoming => return false,
            (None, Some(incoming)) => entry.instance_id = Some(incoming),
            _ => {}
        }

        // Identified streams have a per-instance monotonic counter. Rejecting
        // duplicates here prevents delayed frames from being appended twice
        // after a reconnect. Legacy streams are accepted even if their
        // counters restart because they cannot prove process identity.
        if instance_id.is_some() && entry.has_output && seq <= entry.seq {
            return false;
        }

        entry.buf.extend(bytes.iter().copied());
        entry.seq = seq;
        entry.has_output = true;
        if entry.buf.len() > TERMINAL_SCROLLBACK_MAX_BYTES {
            let overflow = entry.buf.len() - TERMINAL_SCROLLBACK_MAX_BYTES;
            entry.buf.drain(..overflow);
            entry.truncated = true;
        }
        true
    }

    /// [`Self::reconcile_terminal_state_from`] for a report whose connection
    /// does not matter.
    #[cfg(test)]
    pub fn reconcile_terminal_state(
        &self,
        session_id: &Uuid,
        pane_id: u32,
        instance_id: Option<Uuid>,
        lifecycle: TerminalLifecycle,
        status: Option<String>,
        runtime: Option<shared::TerminalRuntimeReconciliation>,
    ) -> Option<TerminalSnapshotState> {
        self.reconcile_terminal_state_from(
            None,
            session_id,
            pane_id,
            instance_id,
            lifecycle,
            status,
            runtime,
        )
    }

    /// Apply an authoritative CLI state report. A running report for a new
    /// instance replaces the old presentation. Non-running reports for a
    /// different instance are stale by definition and are ignored. The
    /// reporting connection is remembered, so that its disconnect marks this
    /// terminal even before its roster report lists the pane.
    #[allow(clippy::too_many_arguments)]
    pub fn reconcile_terminal_state_from(
        &self,
        reporter: Option<Uuid>,
        session_id: &Uuid,
        pane_id: u32,
        instance_id: Option<Uuid>,
        lifecycle: TerminalLifecycle,
        status: Option<String>,
        runtime: Option<shared::TerminalRuntimeReconciliation>,
    ) -> Option<TerminalSnapshotState> {
        let mut entry = self
            .terminal_states
            .entry((*session_id, pane_id))
            .or_default();

        match (entry.instance_id, instance_id) {
            (Some(current), Some(incoming)) if current != incoming => {
                if lifecycle != TerminalLifecycle::Running {
                    return None;
                }
                entry.replace_instance(incoming);
            }
            (None, Some(incoming)) => entry.replace_instance(incoming),
            _ => {}
        }

        // Exited is terminal for one process instance. An idempotent exit is
        // accepted, but a delayed running/disconnected report cannot revive it.
        if entry.lifecycle == TerminalLifecycle::Exited
            && lifecycle != TerminalLifecycle::Exited
            && instance_id.is_some()
        {
            return None;
        }

        entry.lifecycle = lifecycle;
        entry.status = status;
        entry.runtime = runtime;
        entry.reporter = reporter;
        Some(entry.snapshot())
    }

    /// Record the legacy exit event as retained lifecycle state. Matching or
    /// metadata-less exits are accepted; exits from replaced instances are not.
    pub fn record_terminal_exit(
        &self,
        session_id: &Uuid,
        pane_id: u32,
        instance_id: Option<Uuid>,
        status: Option<String>,
    ) -> Option<TerminalSnapshotState> {
        let mut entry = self
            .terminal_states
            .entry((*session_id, pane_id))
            .or_default();
        match (entry.instance_id, instance_id) {
            (Some(current), Some(incoming)) if current != incoming => return None,
            (None, Some(incoming)) => entry.instance_id = Some(incoming),
            _ => {}
        }
        entry.lifecycle = TerminalLifecycle::Exited;
        entry.status = status;
        Some(entry.snapshot())
    }

    /// Current retained presentation and lifecycle. State-only entries are
    /// returned even when a process has not produced any output.
    pub fn terminal_snapshot(
        &self,
        session_id: &Uuid,
        pane_id: u32,
    ) -> Option<TerminalSnapshotState> {
        self.terminal_states
            .get(&(*session_id, pane_id))
            .map(|entry| entry.snapshot())
    }

    /// Identity and liveness without copying the scrollback on every task poll.
    pub(crate) fn terminal_identity(
        &self,
        session_id: Uuid,
        pane_id: u32,
    ) -> Option<(Option<Uuid>, TerminalLifecycle)> {
        self.terminal_states
            .get(&(session_id, pane_id))
            .map(|entry| (entry.instance_id, entry.lifecycle))
    }

    /// Drop a terminal pane's scrollback. Called when the pane is removed
    /// so a later pane reusing the id can't inherit stale frames.
    pub fn clear_terminal_scrollback(&self, session_id: &Uuid, pane_id: u32) {
        self.terminal_states.remove(&(*session_id, pane_id));
    }

    /// Mark the session's currently-running terminals that `select` picks
    /// (by pane and the CLI that last reported the terminal's state) as
    /// transport-disconnected while retaining presentation. Unknown and
    /// exited entries are not rewritten.
    pub fn mark_terminals_disconnected(
        &self,
        session_id: &Uuid,
        select: impl Fn(u32, Option<Uuid>) -> bool,
    ) -> Vec<(u32, TerminalSnapshotState)> {
        let mut changed = Vec::new();
        for mut item in self.terminal_states.iter_mut() {
            let ((sid, pane_id), entry) = item.pair_mut();
            if sid == session_id
                && entry.lifecycle == TerminalLifecycle::Running
                && select(*pane_id, entry.reporter)
            {
                entry.lifecycle = TerminalLifecycle::Disconnected;
                entry.status = None;
                changed.push((*pane_id, entry.snapshot()));
            }
        }
        changed
    }

    /// Returns the original `created_at` if this client_msg_id was already
    /// stored for the session (i.e., this is a retransmit), else None.
    pub fn seen_input_id(&self, session_id: &Uuid, client_msg_id: &str) -> Option<String> {
        self.recent_input_ids.get(session_id).and_then(|ids| {
            ids.iter()
                .find(|(id, _)| id == client_msg_id)
                .map(|(_, created_at)| created_at.clone())
        })
    }

    /// Record a stored web input's client_msg_id for retransmit dedup.
    pub fn record_input_id(&self, session_id: Uuid, client_msg_id: String, created_at: String) {
        const MAX_TRACKED: usize = 64;
        let mut ids = self.recent_input_ids.entry(session_id).or_default();
        ids.push_back((client_msg_id, created_at));
        while ids.len() > MAX_TRACKED {
            ids.pop_front();
        }
    }

    /// Expect one provider-transcript copy of a terminal conversation input.
    /// Correlation is deliberately scoped by session and pane and consumed
    /// once, so two intentional identical prompts remain two prompts.
    pub fn expect_terminal_transcript_echo(
        &self,
        session_id: Uuid,
        pane_id: u32,
        text: String,
        client_msg_id: Option<String>,
    ) {
        let now = Instant::now();
        let mut pending = self
            .pending_terminal_transcript_echoes
            .entry((session_id, pane_id))
            .or_default();
        pending
            .retain(|item| now.duration_since(item.registered_at) <= TERMINAL_TRANSCRIPT_ECHO_TTL);
        pending.push_back(PendingTerminalTranscriptEcho {
            text,
            client_msg_id,
            registered_at: now,
        });
        while pending.len() > MAX_PENDING_TERMINAL_TRANSCRIPT_ECHOES {
            pending.pop_front();
        }
    }

    /// Consume a matching provider-transcript user turn exactly once.
    /// Returns None for raw-terminal/TUI input because those turns have no
    /// server-originated expectation and must still be stored and broadcast.
    pub(crate) fn consume_terminal_transcript_echo(
        &self,
        session_id: &Uuid,
        pane_id: u32,
        text: &str,
    ) -> Option<PendingTerminalTranscriptEcho> {
        let Some(mut pending) = self
            .pending_terminal_transcript_echoes
            .get_mut(&(*session_id, pane_id))
        else {
            return None;
        };
        let now = Instant::now();
        pending
            .retain(|item| now.duration_since(item.registered_at) <= TERMINAL_TRANSCRIPT_ECHO_TTL);
        let Some(index) = pending.iter().position(|item| item.text == text) else {
            return None;
        };
        pending.remove(index)
    }

    /// Cancel an expectation when the server cannot finish submitting or
    /// persisting the terminal conversation input.
    pub fn cancel_terminal_transcript_echo(
        &self,
        session_id: &Uuid,
        pane_id: u32,
        text: &str,
    ) -> bool {
        let Some(mut pending) = self
            .pending_terminal_transcript_echoes
            .get_mut(&(*session_id, pane_id))
        else {
            return false;
        };
        let Some(index) = pending.iter().rposition(|item| item.text == text) else {
            return false;
        };
        pending.remove(index);
        true
    }

    pub fn register_pending_decision(
        &self,
        session_id: Uuid,
        decision_id: String,
        pane_id: Option<u32>,
        kind: shared::MutationKind,
    ) {
        self.pending_decisions
            .insert((session_id, decision_id), PendingDecision { pane_id, kind });
    }

    pub fn claim_pending_decision(
        &self,
        session_id: Uuid,
        decision_id: &str,
        pane_id: Option<u32>,
        kind: shared::MutationKind,
    ) -> Option<PendingDecision> {
        let key = (session_id, decision_id.to_string());
        let current = self.pending_decisions.get(&key)?;
        let matches = current.kind == kind
            && pane_id.is_none_or(|requested| current.pane_id == Some(requested));
        drop(current);
        matches
            .then(|| self.pending_decisions.remove(&key).map(|(_, value)| value))
            .flatten()
    }

    pub fn restore_pending_decision(
        &self,
        session_id: Uuid,
        decision_id: String,
        decision: PendingDecision,
    ) {
        self.pending_decisions
            .entry((session_id, decision_id))
            .or_insert(decision);
    }

    pub(crate) fn begin_omp_answer(
        &self,
        session_id: Uuid,
        pane_id: u32,
        cli_id: Uuid,
        tool_use_id: String,
        request_id: String,
    ) -> Option<oneshot::Receiver<OmpAnswerReceipt>> {
        use dashmap::mapref::entry::Entry;
        let Entry::Vacant(entry) = self.omp_answer_waiters.entry((session_id, pane_id)) else {
            return None;
        };
        let (sender, receiver) = oneshot::channel();
        entry.insert(OmpAnswerWaiter {
            cli_id,
            tool_use_id,
            request_id,
            sender,
        });
        Some(receiver)
    }

    pub(crate) fn finish_omp_answer(
        &self,
        session_id: Uuid,
        pane_id: u32,
        cli_id: Uuid,
        tool_use_id: &str,
        request_id: &str,
        receipt: OmpAnswerReceipt,
    ) -> bool {
        self.omp_answer_waiters
            .remove_if(&(session_id, pane_id), |_, pending| {
                pending.cli_id == cli_id
                    && pending.tool_use_id == tool_use_id
                    && pending.request_id == request_id
            })
            .is_some_and(|(_, pending)| pending.sender.send(receipt).is_ok())
    }

    pub(crate) fn cancel_omp_answer_waiter(
        &self,
        session_id: Uuid,
        pane_id: u32,
        request_id: &str,
    ) {
        self.omp_answer_waiters
            .remove_if(&(session_id, pane_id), |_, pending| {
                pending.request_id == request_id
            });
    }

    /// Atomically reserve an opaque request id before routing a mutation.
    pub fn claim_mutation_request(&self, user_id: Uuid, request_id: &str) -> MutationRequestClaim {
        use dashmap::mapref::entry::Entry;

        match self
            .mutation_requests
            .entry((user_id, request_id.to_string()))
        {
            Entry::Vacant(entry) => {
                entry.insert(MutationRequestState::Pending);
                MutationRequestClaim::New
            }
            Entry::Occupied(entry) => match entry.get() {
                MutationRequestState::Pending => MutationRequestClaim::InFlight,
                MutationRequestState::Complete(ack) => MutationRequestClaim::Replay(ack.clone()),
            },
        }
    }

    /// Retain a bounded acknowledgement window so lost WebSocket frames can
    /// be retried safely with the same request id.
    pub fn complete_mutation_request(
        &self,
        user_id: Uuid,
        request_id: String,
        acknowledgement: ServerToWeb,
    ) {
        const MAX_TRACKED: usize = 128;

        self.mutation_requests.insert(
            (user_id, request_id.clone()),
            MutationRequestState::Complete(acknowledgement),
        );
        let mut order = self.mutation_request_order.entry(user_id).or_default();
        order.push_back(request_id);
        while order.len() > MAX_TRACKED {
            if let Some(expired) = order.pop_front() {
                self.mutation_requests.remove(&(user_id, expired));
            }
        }
    }

    pub fn set_shared_project_refs_for_user(
        &self,
        user_id: Uuid,
        host_path_refs: HashSet<(String, String)>,
        wildcard_paths: HashSet<String>,
    ) {
        if host_path_refs.is_empty() && wildcard_paths.is_empty() {
            self.shared_project_refs.remove(&user_id);
        } else {
            self.shared_project_refs
                .insert(user_id, (host_path_refs, wildcard_paths));
        }
    }

    pub fn set_shared_cluster_machine_access(
        &self,
        user_id: Uuid,
        access: HashMap<Uuid, HashSet<String>>,
    ) {
        if access.is_empty() {
            self.shared_cluster_machine_access.remove(&user_id);
        } else {
            self.shared_cluster_machine_access.insert(user_id, access);
        }
    }

    pub fn clear_shared_cluster_machine_access(&self, user_id: &Uuid) {
        self.shared_cluster_machine_access.remove(user_id);
    }

    #[cfg(test)]
    pub fn cached_shared_project_refs_for_user(
        &self,
        user_id: &Uuid,
    ) -> Option<(HashSet<(String, String)>, HashSet<String>)> {
        self.shared_project_refs
            .get(user_id)
            .map(|entry| entry.value().clone())
    }

    // CLI client management
    pub fn register_cli(
        &self,
        cli_id: Uuid,
        user_id: Uuid,
        sender: mpsc::Sender<ServerToCli>,
        version: Option<String>,
    ) {
        self.cli_senders.insert(cli_id, sender);
        self.cli_sessions.insert(cli_id, Vec::new());
        self.cli_users.insert(cli_id, user_id);
        if let Some(version) = version.filter(|v| !v.trim().is_empty()) {
            self.cli_versions.insert(cli_id, version);
        } else {
            self.cli_versions.remove(&cli_id);
        }
        tracing::info!("CLI client registered: {} (user: {})", cli_id, user_id);
        // Broadcast updated client list to all web clients
        self.broadcast_cli_clients_update();
    }

    pub fn unregister_cli(&self, cli_id: &Uuid) {
        // Detach the CLI's instances while its owner is still known, so the
        // machine lists hear that its projects stopped. A connection that a
        // same-machine reconnect replaced is no longer attached and detaches
        // nothing.
        self.detach_cli_instances(cli_id);
        self.cli_senders.remove(cli_id);
        let owner = self.cli_users.remove(cli_id).map(|(_, uid)| uid);
        self.cli_versions.remove(cli_id);
        self.cli_capabilities.remove(cli_id);
        self.omp_answer_waiters
            .retain(|_, pending| pending.cli_id != *cli_id);
        // Dropping a waiter answers its request as not confirmed at once.
        self.autopilot_waiters
            .retain(|_, pending| pending.cli_id != *cli_id);
        self.autopilot_prompts_waiters
            .retain(|_, pending| pending.cli_id != *cli_id);
        let keys_to_remove: Vec<(Uuid, Provider)> = self
            .cli_usage_limits
            .iter()
            .filter(|entry| entry.key().0 == *cli_id)
            .map(|entry| *entry.key())
            .collect();
        for key in keys_to_remove {
            self.cli_usage_limits.remove(&key);
        }
        self.cli_sessions.remove(cli_id);
        tracing::info!("CLI client unregistered: {}", cli_id);
        // Broadcast updated client list to all web clients
        self.broadcast_cli_clients_update();
        // Broadcast updated machines (is_running depends on active CLI sessions)
        if let Some(user_id) = owner {
            self.broadcast_machines_update_for_user(&user_id);
        }
    }

    pub fn set_session_project(&self, session_id: Uuid, project_id: String) {
        self.session_projects.insert(session_id, project_id);
    }

    /// The primary instance's machine, which the session's runtime access
    /// has always been evaluated against.
    pub fn session_machine_id(&self, session_id: &Uuid) -> Option<Uuid> {
        let session = self.sessions.get(session_id)?;
        if let Some(machine_id) = session.machine_id {
            return Some(machine_id);
        }
        let cli_owner = session
            .cli_client_id
            .and_then(|cli_id| self.cli_users.get(&cli_id).map(|owner| *owner));
        let hostname = session.hostname.as_deref().map(normalize_machine_hostname);
        let working_dir = session.working_dir.as_deref().map(normalize_project_path);
        drop(session);
        let project_id = self.project_for_session(session_id);

        // Mixed-version rollout fallback: an older hosted CLI cannot send the
        // stable machine ID. Accept only one unambiguous owner/host/project
        // match; multiple matches fail closed instead of widening access.
        let candidates = self
            .machine_infos
            .iter()
            .filter_map(|machine| {
                let machine_id = *machine.key();
                if cli_owner.is_some_and(|owner| self.daemon_owner(&machine_id) != Some(owner))
                    || hostname.as_ref().is_some_and(|hostname| {
                        normalize_machine_hostname(&machine.hostname) != hostname.as_str()
                    })
                {
                    return None;
                }
                let matches_project =
                    self.machine_projects
                        .get(&machine_id)
                        .is_some_and(|projects| {
                            projects.iter().any(|project| {
                                project_id.as_ref().is_some_and(|project_id| {
                                    project.project_id == project_id.as_str()
                                }) || working_dir.as_ref().is_some_and(|working_dir| {
                                    normalize_project_path(&project.path) == working_dir.as_str()
                                })
                            })
                        });
                matches_project.then_some(machine_id)
            })
            .collect::<Vec<_>>();
        if candidates.len() == 1 {
            Some(candidates[0])
        } else {
            None
        }
    }

    /// Apply a narrowed membership policy to already-attached live sessions.
    /// `None` means all machines and requires no detach. An explicit policy
    /// fails closed for older hosted CLIs that cannot identify their machine.
    pub async fn enforce_cluster_machine_access_for_user(
        &self,
        cluster_owner: Uuid,
        user_id: Uuid,
        allowed_machine_ids: Option<&HashSet<Uuid>>,
    ) -> usize {
        let Some(allowed_machine_ids) = allowed_machine_ids else {
            return 0;
        };
        let viewer_connections = self
            .web_users
            .iter()
            .filter(|entry| *entry.value() == user_id)
            .map(|entry| *entry.key())
            .collect::<HashSet<_>>();
        if viewer_connections.is_empty() {
            return 0;
        }

        let hosted_sessions = self
            .sessions
            .iter()
            .filter_map(|session| {
                session
                    .cli_client_id
                    .and_then(|cli_id| self.cli_users.get(&cli_id).map(|owner| *owner))
                    .is_some_and(|owner| owner == cluster_owner)
                    .then_some(session.session_id)
            })
            .collect::<Vec<_>>();
        // A viewer may stay attached while any of the session's instances runs
        // on a machine they may still use, which is the rule attaching
        // applies; controls for the other instances' tabs are refused one by
        // one. An instance that reported no machine is the session's only one,
        // and the legacy inference names its machine.
        let denied_sessions = hosted_sessions
            .iter()
            .filter(|session_id| {
                !self.session_attachments(session_id).iter().any(|instance| {
                    instance
                        .machine_id
                        .or_else(|| self.session_machine_id(session_id))
                        .is_some_and(|machine_id| allowed_machine_ids.contains(&machine_id))
                })
            })
            .copied()
            .collect::<HashSet<_>>();
        // Where the viewer stays, the instance set is sent again so that each
        // instance's access for them is evaluated afresh on its way out.
        for session_id in hosted_sessions
            .iter()
            .filter(|session_id| !denied_sessions.contains(session_id))
        {
            let viewing = self.sessions.get(session_id).is_some_and(|session| {
                session
                    .web_connection_ids
                    .iter()
                    .any(|connection_id| viewer_connections.contains(connection_id))
            });
            if viewing {
                self.broadcast_session_instances(session_id);
            }
        }
        let mut affected_sessions = Vec::new();
        let mut affected_connections = HashSet::new();
        for mut session in self.sessions.iter_mut() {
            if !denied_sessions.contains(&session.session_id) {
                continue;
            }
            let before = session.web_connection_ids.len();
            session.web_connection_ids.retain(|connection_id| {
                if viewer_connections.contains(connection_id) {
                    affected_connections.insert(*connection_id);
                    false
                } else {
                    true
                }
            });
            if session.web_connection_ids.len() != before {
                affected_sessions.push(session.session_id);
            }
        }

        for session_id in &affected_sessions {
            self.clear_lifecycle_for_session_user(*session_id, user_id);
        }
        for connection_id in affected_connections {
            self.send_to_web(
                &connection_id,
                ServerToWeb::Error {
                    message: "Machine access was removed by the cluster owner".to_string(),
                },
            )
            .await;
        }
        affected_sessions.len()
    }

    pub fn set_cli_capabilities(&self, cli_id: Uuid, capabilities: Vec<String>) {
        self.cli_capabilities
            .insert(cli_id, capabilities.into_iter().collect());
    }

    pub fn session_supports_capability(&self, session_id: &Uuid, capability: &str) -> bool {
        self.sessions
            .get(session_id)
            .and_then(|session| session.cli_client_id)
            .and_then(|cli_id| self.cli_capabilities.get(&cli_id))
            .is_some_and(|capabilities| capabilities.contains(capability))
    }

    /// Record the inventory the instance on `machine_id` reported (`None` for
    /// an instance that reported no machine).
    pub fn set_lifecycle_inventory(
        &self,
        session_id: Uuid,
        machine_id: Option<Uuid>,
        inventory: shared::CliLifecycleInventory,
    ) {
        let mut inventories = self.lifecycle_inventories.entry(session_id).or_default();
        inventories.retain(|(machine, _)| *machine != machine_id);
        inventories.push((machine_id, inventory));
    }

    /// One inventory per attached instance that has reported one, primary
    /// first, each with its machine: what a viewer attaching now is replayed.
    pub fn attached_lifecycle_inventories(
        &self,
        session_id: &Uuid,
    ) -> Vec<(Option<Uuid>, shared::CliLifecycleInventory)> {
        let machines: Vec<Option<Uuid>> = self
            .session_attachments(session_id)
            .iter()
            .map(|instance| instance.machine_id)
            .collect();
        let Some(inventories) = self.lifecycle_inventories.get(session_id) else {
            return Vec::new();
        };
        machines
            .into_iter()
            .filter_map(|machine_id| {
                inventories
                    .iter()
                    .find(|(machine, _)| *machine == machine_id)
                    .cloned()
            })
            .collect()
    }

    /// The single inventory older readers expect, with the machine it is
    /// sent under: the primary's, and nothing while the primary has not
    /// reported one. Their reboot and lifecycle requests name no machine and
    /// so reach the primary; another machine's inventory, even one reported
    /// first, would have their confirmation count tabs the request does not
    /// restart. With no instance attached it is the latest one reported,
    /// under no machine, as a session with one instance always had.
    pub fn primary_lifecycle_inventory(
        &self,
        session_id: &Uuid,
    ) -> Option<(Option<Uuid>, shared::CliLifecycleInventory)> {
        let primary = self.primary_instance(session_id);
        let inventories = self.lifecycle_inventories.get(session_id)?;
        match primary {
            Some(primary) => inventories
                .iter()
                .find(|(machine, _)| *machine == primary.machine_id)
                .cloned(),
            None => inventories
                .last()
                .map(|(_, inventory)| (None, inventory.clone())),
        }
    }

    /// [`Self::primary_lifecycle_inventory`] without its machine.
    pub fn lifecycle_inventory(&self, session_id: &Uuid) -> Option<shared::CliLifecycleInventory> {
        self.primary_lifecycle_inventory(session_id)
            .map(|(_, inventory)| inventory)
    }

    pub fn claim_lifecycle_request(
        &self,
        request_id: Uuid,
        session_id: Uuid,
        user_id: Uuid,
        operation: shared::CliLifecycleOperation,
    ) -> LifecycleRequestClaim {
        if let Some(existing) = self.lifecycle_requests.get(&request_id) {
            if existing.session_id != session_id
                || existing.user_id != user_id
                || existing.operation != operation
            {
                return LifecycleRequestClaim::Conflict;
            }
            return if existing.phase.is_terminal() {
                LifecycleRequestClaim::Replay(existing.clone())
            } else {
                LifecycleRequestClaim::InFlight(existing.clone())
            };
        }

        let state = LifecycleRequestState {
            request_id,
            session_id,
            user_id,
            operation,
            phase: shared::CliLifecyclePhase::Accepted,
            message: None,
            inventory: self.lifecycle_inventory(&session_id),
            machine_id: None,
            created_at: Instant::now(),
            updated_at: Instant::now(),
        };
        self.lifecycle_requests.insert(request_id, state);
        let mut order = self
            .lifecycle_request_order
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        order.push_back(request_id);
        while order.len() > MAX_LIFECYCLE_REQUESTS {
            if let Some(expired) = order.pop_front() {
                self.lifecycle_requests.remove(&expired);
            }
        }
        LifecycleRequestClaim::New
    }

    pub fn update_lifecycle_request(
        &self,
        request_id: Uuid,
        session_id: Uuid,
        operation: shared::CliLifecycleOperation,
        phase: shared::CliLifecyclePhase,
        message: Option<String>,
        inventory: Option<shared::CliLifecycleInventory>,
    ) -> Option<LifecycleRequestState> {
        let mut state = self.lifecycle_requests.get_mut(&request_id)?;
        if state.session_id != session_id || state.operation != operation {
            return None;
        }
        // No delayed event, including a second terminal event, can overwrite
        // the first authoritative outcome retained for idempotent replay.
        if state.phase.is_terminal() {
            return None;
        }
        state.phase = phase;
        state.message = message;
        if inventory.is_some() {
            state.inventory = inventory;
        }
        state.updated_at = Instant::now();
        Some(state.clone())
    }

    /// [`Self::update_lifecycle_request`] for progress an instance reported.
    /// A request bound to one machine accepts progress only from that
    /// machine's instance; an unbound one is bound to the first that reports,
    /// so the status viewers receive names it.
    #[allow(clippy::too_many_arguments)]
    pub fn update_lifecycle_request_from_instance(
        &self,
        request_id: Uuid,
        session_id: Uuid,
        machine_id: Option<Uuid>,
        operation: shared::CliLifecycleOperation,
        phase: shared::CliLifecyclePhase,
        message: Option<String>,
        inventory: Option<shared::CliLifecycleInventory>,
    ) -> Option<LifecycleRequestState> {
        {
            let mut state = self.lifecycle_requests.get_mut(&request_id)?;
            if state.session_id != session_id || state.operation != operation {
                return None;
            }
            match state.machine_id {
                Some(bound) if Some(bound) != machine_id => return None,
                Some(_) => {}
                None => state.machine_id = machine_id,
            }
        }
        self.update_lifecycle_request(request_id, session_id, operation, phase, message, inventory)
    }

    /// Bind a request just claimed to the instance it is sent to: the
    /// machine (`None` for an instance that reported none, which leaves the
    /// request to bind to its first reporter) and that instance's inventory.
    /// The claim recorded the primary's inventory, which a request for
    /// another machine must not carry, so the inventory is replaced even when
    /// the target has reported none.
    pub fn bind_lifecycle_request(
        &self,
        request_id: Uuid,
        machine_id: Option<Uuid>,
        inventory: Option<shared::CliLifecycleInventory>,
    ) {
        if let Some(mut state) = self.lifecycle_requests.get_mut(&request_id) {
            state.machine_id = machine_id;
            state.inventory = inventory;
        }
    }

    pub fn timeout_lifecycle_request(&self, request_id: Uuid) -> Option<LifecycleRequestState> {
        let mut state = self.lifecycle_requests.get_mut(&request_id)?;
        if state.phase.is_terminal() {
            return None;
        }
        state.phase = shared::CliLifecyclePhase::TimedOut;
        state.message = Some(
            "The CLI did not finish the lifecycle operation in time; inspect or restart it on the project host."
                .to_string(),
        );
        state.updated_at = Instant::now();
        Some(state.clone())
    }

    pub fn clear_lifecycle_for_session_user(&self, session_id: Uuid, user_id: Uuid) {
        let request_ids: Vec<Uuid> = self
            .lifecycle_requests
            .iter()
            .filter(|entry| entry.session_id == session_id && entry.user_id == user_id)
            .map(|entry| *entry.key())
            .collect();
        for request_id in request_ids {
            self.lifecycle_requests.remove(&request_id);
        }
    }

    pub fn set_web_capabilities(&self, connection_id: Uuid, capabilities: Vec<String>) {
        self.web_capabilities
            .insert(connection_id, capabilities.into_iter().collect());
    }

    pub fn web_supports_capability(&self, connection_id: &Uuid, capability: &str) -> bool {
        self.web_capabilities
            .get(connection_id)
            .is_some_and(|capabilities| capabilities.contains(capability))
    }

    pub fn set_daemon_capabilities(&self, machine_id: Uuid, capabilities: Vec<String>) {
        self.set_codex_support(
            machine_id,
            capabilities
                .iter()
                .any(|capability| capability == shared::CODEX_INSTANCES_CAPABILITY),
        );
        self.daemon_capabilities
            .insert(machine_id, capabilities.into_iter().collect());
    }

    pub fn daemon_supports_capability(&self, machine_id: &Uuid, capability: &str) -> bool {
        self.daemon_capabilities
            .get(machine_id)
            .is_some_and(|capabilities| capabilities.contains(capability))
    }

    pub fn project_for_session(&self, session_id: &Uuid) -> Option<String> {
        self.session_projects
            .get(session_id)
            .map(|entry| entry.clone())
    }

    pub fn is_project_connected(&self, project_id: &str) -> bool {
        self.session_projects.iter().any(|entry| {
            entry.value().as_str() == project_id && self.is_session_active(entry.key())
        })
    }

    pub fn active_session_for_project(&self, project_id: &str) -> Option<Uuid> {
        self.session_projects
            .iter()
            .filter(|entry| entry.value().as_str() == project_id)
            .map(|entry| *entry.key())
            .find(|session_id| self.is_session_active(session_id))
    }

    /// The sessions known to belong to `project_id`: its own id, which every
    /// CLI uses as the session id, and any session in memory mapped to it.
    pub fn project_session_ids(&self, project_id: &str) -> Vec<Uuid> {
        let mut session_ids: Vec<Uuid> = Uuid::parse_str(project_id).into_iter().collect();
        for entry in self.session_projects.iter() {
            if entry.value().as_str() == project_id && !session_ids.contains(entry.key()) {
                session_ids.push(*entry.key());
            }
        }
        session_ids
    }

    /// Machines whose daemon inventory lists `project_id`, connected or not.
    pub fn machines_listing_project(&self, project_id: &str) -> Vec<Uuid> {
        self.machine_projects
            .iter()
            .filter(|entry| entry.iter().any(|project| project.project_id == project_id))
            .map(|entry| *entry.key())
            .collect()
    }

    /// Machines whose connected daemon itself reports running `project_id`,
    /// sorted: the daemon's own inventory, not the machine lists' projection,
    /// which marks a project running from its attached instances. So this
    /// includes a machine whose instance is not attached: one still
    /// starting, or reconnecting. A disconnected daemon's report is not
    /// trusted; its running flags are cleared when it leaves.
    pub fn machines_running_project(&self, project_id: &str) -> Vec<Uuid> {
        let reporting: Vec<Uuid> = self
            .machine_projects
            .iter()
            .filter(|entry| {
                entry
                    .iter()
                    .any(|project| project.project_id == project_id && project.is_running)
            })
            .map(|entry| *entry.key())
            .collect();
        let mut machines: Vec<Uuid> = reporting
            .into_iter()
            .filter(|machine_id| self.is_daemon_connected(machine_id))
            .collect();
        machines.sort();
        machines
    }

    /// Best-effort immediate revocation after account suspension. Persistent
    /// route guards remain authoritative if a socket races this fan-out.
    pub async fn disconnect_user(&self, user_id: &str) {
        let Ok(user_uuid) = Uuid::parse_str(user_id) else {
            return;
        };
        let web_ids = self
            .web_users
            .iter()
            .filter(|entry| *entry.value() == user_uuid)
            .map(|entry| *entry.key())
            .collect::<Vec<_>>();
        for connection_id in web_ids {
            let _ = self
                .send_to_web(
                    &connection_id,
                    ServerToWeb::AuthenticationFailed {
                        reason: "Cluster account is suspended".to_string(),
                    },
                )
                .await;
            self.unregister_web(&connection_id);
        }

        let cli_ids = self
            .cli_users
            .iter()
            .filter(|entry| *entry.value() == user_uuid)
            .map(|entry| *entry.key())
            .collect::<Vec<_>>();
        for cli_id in cli_ids {
            let _ = self
                .send_to_cli(
                    &cli_id,
                    ServerToCli::RegistrationFailed {
                        reason: "Cluster account is suspended".to_string(),
                    },
                )
                .await;
            self.unregister_cli(&cli_id);
        }

        let daemon_ids = self
            .daemon_users
            .iter()
            .filter(|entry| *entry.value() == user_uuid)
            .map(|entry| *entry.key())
            .collect::<Vec<_>>();
        for machine_id in daemon_ids {
            let _ = self
                .send_to_daemon(
                    &machine_id,
                    ServerToDaemon::RegistrationFailed {
                        reason: "Cluster account is suspended".to_string(),
                    },
                )
                .await;
            self.unregister_daemon(&machine_id);
        }
    }

    pub fn notify_project_access_changed(
        &self,
        user_id: &Uuid,
        project_id: &str,
        change: ProjectAccessChange,
        role: Option<&str>,
    ) {
        let message = ServerToWeb::ProjectAccessChanged {
            project_id: project_id.to_string(),
            change,
            role: role.map(ToString::to_string),
        };
        for entry in self.web_users.iter() {
            if entry.value() != user_id {
                continue;
            }
            if let Some(sender) = self.web_senders.get(entry.key()) {
                let _ = sender.try_send(message.clone());
            }
        }
    }

    /// Revoke one user's live project associations without stopping another
    /// member's runtime. Database membership remains authoritative.
    pub async fn revoke_project_access_for_user(&self, project_id: &str, user_id: &Uuid) -> usize {
        let web_ids = self
            .web_users
            .iter()
            .filter(|entry| entry.value() == user_id)
            .map(|entry| *entry.key())
            .collect::<HashSet<_>>();
        let session_ids = self
            .session_projects
            .iter()
            .filter(|entry| entry.value().as_str() == project_id)
            .map(|entry| *entry.key())
            .collect::<Vec<_>>();
        let mut affected = 0;
        let mut revoked_cli_ids = HashSet::new();

        for session_id in session_ids {
            self.clear_lifecycle_for_session_user(session_id, *user_id);
            let mut instance_clis = Vec::new();
            if let Some(mut session) = self.sessions.get_mut(&session_id) {
                let before = session.web_connection_ids.len();
                session
                    .web_connection_ids
                    .retain(|connection_id| !web_ids.contains(connection_id));
                affected += before - session.web_connection_ids.len();
                instance_clis = session
                    .instances
                    .iter()
                    .map(|instance| instance.cli_id)
                    .collect();
            }
            // Every instance the revoked account runs is rejected on its own
            // connection, not only the primary.
            let revoked_clis = instance_clis.into_iter().filter(|cli_id| {
                self.cli_users
                    .get(cli_id)
                    .is_some_and(|owner| owner.value() == user_id)
            });
            for cli_id in revoked_clis.collect::<Vec<_>>() {
                let _ = self
                    .send_to_cli(
                        &cli_id,
                        ServerToCli::SessionRejected {
                            session_id,
                            reason: "Project membership was revoked".to_string(),
                        },
                    )
                    .await;
                self.detach_cli_instance(&session_id, &cli_id);
                if self
                    .cli_sessions
                    .get(&cli_id)
                    .is_none_or(|sessions| sessions.is_empty())
                {
                    revoked_cli_ids.insert(cli_id);
                }
                affected += 1;
            }
        }
        for cli_id in revoked_cli_ids {
            self.unregister_cli(&cli_id);
        }
        self.shared_project_refs.remove(user_id);
        self.shared_cluster_machine_access.remove(user_id);
        self.notify_project_access_changed(user_id, project_id, ProjectAccessChange::Revoked, None);
        affected
    }

    /// Check if a CLI client is currently connected (has an active sender)
    pub fn is_cli_connected(&self, cli_id: &Uuid) -> bool {
        self.cli_senders.contains_key(cli_id)
    }

    pub fn is_web_connected(&self, connection_id: &Uuid) -> bool {
        self.web_senders.contains_key(connection_id)
    }

    pub fn is_daemon_connected(&self, machine_id: &Uuid) -> bool {
        self.daemon_senders.contains_key(machine_id)
    }

    // Daemon management
    pub fn register_daemon(
        &self,
        machine_id: Uuid,
        user_id: Uuid,
        sender: mpsc::Sender<ServerToDaemon>,
        mut machine: MachineInfo,
        projects: Vec<MachineProjectInfo>,
    ) {
        self.fail_local_project_requests_for_machine(&machine_id);
        // A new connection replaces the old one, which will not answer a
        // start sent on it.
        self.fail_instance_starts_for_machine(&machine_id);
        self.codex_daemon_registering(&machine_id);
        // Nor will it answer a project start, and what this machine refused
        // or failed before is decided again now that it has registered.
        let mut affected = self.drop_machine_outcomes(&machine_id);
        affected.extend(self.machine_project_ids(&machine_id));
        self.daemon_capabilities.remove(&machine_id);
        let existing_deepseek = self
            .machine_infos
            .get(&machine_id)
            .and_then(|m| m.deepseek_backend.clone());
        machine.machine_id = machine_id;
        machine.last_seen = Some(chrono::Utc::now().to_rfc3339());
        machine.deepseek_backend =
            merge_deepseek_backend(existing_deepseek, machine.deepseek_backend);
        self.daemon_senders.insert(machine_id, sender);
        self.daemon_users.insert(machine_id, user_id);
        self.machine_infos.insert(machine_id, machine);
        let running_count = projects.iter().filter(|p| p.is_running).count();
        tracing::info!(
            "Daemon {} register: {} projects ({} running)",
            machine_id,
            projects.len(),
            running_count,
        );
        // The open-state fields of a project entry are the server's; a
        // daemon reports none, and whatever one sent is discarded.
        let mut projects = projects;
        projects.iter_mut().for_each(Self::clear_open_state_fields);
        affected.extend(projects.iter().map(|project| project.project_id.clone()));
        let before = self.machine_projects.insert(machine_id, projects);
        self.codex_projects_listed(&machine_id, before.as_deref());
        affected.sort();
        affected.dedup();
        for project_id in &affected {
            self.report_open_state_change(project_id, false);
        }
        self.broadcast_machines_update_for_user(&user_id);
        tracing::info!("Daemon registered: {} (user: {})", machine_id, user_id);
    }

    pub fn unregister_daemon(&self, machine_id: &Uuid) {
        let owner = self.daemon_users.get(machine_id).map(|entry| *entry);
        self.daemon_senders.remove(machine_id);
        self.daemon_capabilities.remove(machine_id);
        self.fail_local_project_requests_for_machine(machine_id);
        self.fail_instance_starts_for_machine(machine_id);
        self.give_up_codex_requests(machine_id);
        // A start sent on this connection will not be answered either.
        let mut affected = self.drop_machine_outcomes(machine_id);
        affected.extend(self.machine_project_ids(machine_id));
        // Keep machine metadata/project snapshot to avoid UI flicker during transient daemon reconnects.
        if let Some(mut machine) = self.machine_infos.get_mut(machine_id) {
            machine.last_seen = Some(chrono::Utc::now().to_rfc3339());
        }
        // Without the daemon we can't trust the `is_running` flags — the
        // processes may still be running, but we have no way to interact with
        // them. Mark all projects as not running so the UI doesn't advertise
        // them as bootable/attachable via this machine.
        if let Some(mut projects) = self.machine_projects.get_mut(machine_id) {
            for p in projects.iter_mut() {
                p.is_running = false;
                p.pid = None;
            }
        }
        // This machine's part in each of its projects changed with that.
        affected.sort();
        affected.dedup();
        for project_id in &affected {
            self.report_open_state_change(project_id, false);
        }

        if let Some(user_id) = owner {
            self.broadcast_machines_update_for_user(&user_id);
        }

        tracing::info!("Daemon unregistered: {}", machine_id);
    }

    pub fn update_daemon_projects(&self, machine_id: &Uuid, projects: Vec<MachineProjectInfo>) {
        let running_count = projects.iter().filter(|p| p.is_running).count();
        // Log when project count or running set changes (not every heartbeat)
        let prev = self
            .machine_projects
            .get(machine_id)
            .map(|p| (p.len(), p.iter().filter(|pp| pp.is_running).count()));
        let current = (projects.len(), running_count);
        if prev != Some(current) {
            tracing::info!(
                "Daemon {} project state: {} projects ({} running)",
                machine_id,
                projects.len(),
                running_count,
            );
        }
        // The open-state fields of a project entry are the server's; a
        // daemon reports none, and whatever one sent is discarded.
        let mut projects = projects;
        projects.iter_mut().for_each(Self::clear_open_state_fields);
        // The projects whose part on this machine this inventory may change:
        // one it lists, or listed before, differently, and one a start is
        // still pending for, whose time limit is noticed here.
        let before = self
            .machine_projects
            .get(machine_id)
            .map(|projects| projects.clone())
            .unwrap_or_default();
        let shown = |project: &MachineProjectInfo| (project.is_running, project.last_error.clone());
        let mut affected: Vec<String> = Vec::new();
        for project in &projects {
            if project.is_running {
                self.note_machine_runs(&project.project_id, machine_id);
            }
            let changed = before
                .iter()
                .find(|listed| listed.project_id == project.project_id)
                .is_none_or(|listed| shown(listed) != shown(project));
            if changed
                || self
                    .machine_outcome(&project.project_id, machine_id)
                    .is_some_and(|outcome| outcome.is_start_pending())
            {
                affected.push(project.project_id.clone());
            }
        }
        affected.extend(
            before
                .iter()
                .filter(|listed| {
                    !projects
                        .iter()
                        .any(|project| project.project_id == listed.project_id)
                })
                .map(|listed| listed.project_id.clone()),
        );
        let before = self.machine_projects.insert(*machine_id, projects);
        self.codex_projects_listed(machine_id, before.as_deref());
        if let Some(mut machine) = self.machine_infos.get_mut(machine_id) {
            machine.last_seen = Some(chrono::Utc::now().to_rfc3339());
        }
        for project_id in &affected {
            self.report_open_state_change(project_id, false);
        }
        if let Some(owner) = self.daemon_users.get(machine_id).map(|entry| *entry) {
            self.broadcast_machines_update_for_user(&owner);
        }
    }

    pub fn update_daemon_machine_info(&self, machine_id: &Uuid, mut machine: MachineInfo) {
        let existing_deepseek = self
            .machine_infos
            .get(machine_id)
            .and_then(|m| m.deepseek_backend.clone());
        machine.machine_id = *machine_id;
        machine.last_seen = Some(chrono::Utc::now().to_rfc3339());
        machine.deepseek_backend =
            merge_deepseek_backend(existing_deepseek, machine.deepseek_backend);
        self.machine_infos.insert(*machine_id, machine);
        if let Some(owner) = self.daemon_users.get(machine_id).map(|entry| *entry) {
            self.broadcast_machines_update_for_user(&owner);
        }
    }

    pub fn apply_web_deepseek_config(
        &self,
        machine_id: &Uuid,
        api_base_url: Option<String>,
        api_key: Option<String>,
        clear_api_key: bool,
    ) {
        let owner = self.daemon_users.get(machine_id).map(|entry| *entry);
        if let Some(mut machine) = self.machine_infos.get_mut(machine_id) {
            let mut backend = machine
                .deepseek_backend
                .clone()
                .unwrap_or(DeepseekBackendInfo {
                    api_base_url: None,
                    api_key: None,
                    api_key_configured: false,
                });

            if let Some(url) = normalize_optional_string(api_base_url) {
                backend.api_base_url = Some(url);
            }

            if clear_api_key {
                backend.api_key = None;
                backend.api_key_configured = false;
            } else if let Some(key) = normalize_optional_string(api_key) {
                backend.api_key = Some(key);
                backend.api_key_configured = true;
            } else {
                backend.api_key_configured = backend.api_key.is_some();
            }

            machine.deepseek_backend = Some(backend);
            machine.last_seen = Some(chrono::Utc::now().to_rfc3339());
        }

        if let Some(user_id) = owner {
            self.broadcast_machines_update_for_user(&user_id);
        }
    }

    pub async fn send_to_daemon(&self, machine_id: &Uuid, msg: ServerToDaemon) -> bool {
        let sender = self.daemon_senders.get(machine_id).map(|s| s.clone());
        if let Some(sender) = sender {
            matches!(
                tokio::time::timeout(Duration::from_secs(5), sender.send(msg)).await,
                Ok(Ok(()))
            )
        } else {
            false
        }
    }

    pub fn complete_project_runtime_stop(
        &self,
        request_id: Uuid,
        project_id: String,
        success: bool,
        remaining_pane_hosts: usize,
        error: Option<String>,
    ) {
        if let Some((_, waiter)) = self.daemon_stop_waiters.remove(&request_id) {
            let _ = waiter.send((project_id, success, remaining_pane_hosts, error));
        } else {
            tracing::warn!(%request_id, "ignored unknown project-runtime stop acknowledgement");
        }
    }

    /// Stop every known machine-local runtime for a project and, for capable
    /// daemons, wait until no pane host remains. Legacy daemons receive the
    /// backward-compatible uncorrelated stop; they predate persistent hosts.
    pub async fn confirm_project_runtime_stopped(&self, project_id: &str) -> anyhow::Result<usize> {
        let machine_ids = self
            .machine_projects
            .iter()
            .filter(|entry| entry.iter().any(|project| project.project_id == project_id))
            .map(|entry| *entry.key())
            .collect::<Vec<_>>();
        let mut confirmed = 0;
        for machine_id in machine_ids {
            if !self
                .daemon_supports_capability(&machine_id, shared::PANE_HOST_CLEANUP_ACK_CAPABILITY)
            {
                anyhow::ensure!(
                    self.send_to_daemon(
                        &machine_id,
                        ServerToDaemon::StopProjectCli {
                            project_id: project_id.to_string(),
                            request_id: None,
                        },
                    )
                    .await,
                    "project host daemon is offline during cleanup"
                );
                confirmed += 1;
                continue;
            }

            let request_id = Uuid::new_v4();
            let (tx, rx) = oneshot::channel();
            self.daemon_stop_waiters.insert(request_id, tx);
            if !self
                .send_to_daemon(
                    &machine_id,
                    ServerToDaemon::StopProjectCli {
                        project_id: project_id.to_string(),
                        request_id: Some(request_id),
                    },
                )
                .await
            {
                self.daemon_stop_waiters.remove(&request_id);
                anyhow::bail!("project host daemon disconnected during cleanup");
            }
            let result = tokio::time::timeout(Duration::from_secs(20), rx).await;
            self.daemon_stop_waiters.remove(&request_id);
            let (ack_project, success, remaining, error) = result
                .map_err(|_| anyhow::anyhow!("project runtime cleanup acknowledgement timed out"))?
                .map_err(|_| anyhow::anyhow!("project runtime cleanup acknowledgement was lost"))?;
            anyhow::ensure!(
                ack_project == project_id,
                "project runtime cleanup identity mismatch"
            );
            anyhow::ensure!(
                success && remaining == 0,
                "project runtime cleanup incomplete: {}",
                error.unwrap_or_else(|| format!("{remaining} pane host(s) remain"))
            );
            confirmed += 1;
        }
        Ok(confirmed)
    }

    pub async fn stop_project_runtime(&self, project_id: &str) -> usize {
        self.stop_project_runtime_with_reason(
            project_id,
            format!("Project {project_id} runtime was stopped by a cluster administrator"),
        )
        .await
    }

    pub async fn stop_project_runtime_with_reason(
        &self,
        project_id: &str,
        reason: String,
    ) -> usize {
        let project_sessions = self
            .session_projects
            .iter()
            .filter(|entry| entry.value().as_str() == project_id)
            .map(|entry| *entry.key())
            .collect::<Vec<_>>();
        let affected_sessions = project_sessions
            .into_iter()
            .filter_map(|session_id| {
                self.sessions.get(&session_id).map(|session| {
                    (
                        session_id,
                        session
                            .instances
                            .iter()
                            .map(|instance| instance.cli_id)
                            .collect::<Vec<_>>(),
                        session.web_connection_ids.clone(),
                    )
                })
            })
            .collect::<Vec<_>>();
        let mut cli_ids = HashSet::new();
        let mut sent = 0;
        for (session_id, instance_clis, web_ids) in &affected_sessions {
            self.lifecycle_inventories.remove(session_id);
            let lifecycle_ids: Vec<Uuid> = self
                .lifecycle_requests
                .iter()
                .filter(|entry| entry.session_id == *session_id)
                .map(|entry| *entry.key())
                .collect();
            for request_id in lifecycle_ids {
                self.lifecycle_requests.remove(&request_id);
            }
            // Every instance is rejected on its own connection; stopping the
            // project's runtime stops it on every machine.
            for cli_id in instance_clis {
                if self
                    .send_to_cli(
                        cli_id,
                        ServerToCli::SessionRejected {
                            session_id: *session_id,
                            reason: reason.clone(),
                        },
                    )
                    .await
                {
                    sent += 1;
                }
                cli_ids.insert(*cli_id);
            }
            for web_id in web_ids {
                let _ = self
                    .send_to_web(
                        web_id,
                        ServerToWeb::Error {
                            message: reason.clone(),
                        },
                    )
                    .await;
            }
            if let Some(mut session) = self.sessions.get_mut(session_id) {
                session.web_connection_ids.clear();
            }
        }
        for cli_id in cli_ids {
            self.unregister_cli(&cli_id);
        }

        let machine_ids = self
            .machine_projects
            .iter()
            .filter(|entry| entry.iter().any(|project| project.project_id == project_id))
            .map(|entry| *entry.key())
            .collect::<Vec<_>>();
        for machine_id in machine_ids {
            if self
                .send_to_daemon(
                    &machine_id,
                    ServerToDaemon::StopProjectCli {
                        project_id: project_id.to_string(),
                        request_id: None,
                    },
                )
                .await
            {
                // A tab still waiting for this machine's instance fails now
                // and says why, as when a close stops the machine.
                self.end_tab_starts_for_stop(project_id, &machine_id);
                sent += 1;
            }
        }
        sent
    }

    /// Stop transports and erase all in-memory session state scoped to one
    /// canonical project. Daemon machine inventory represents the local
    /// checkout and intentionally remains available for a later fresh start.
    pub async fn purge_project_state(&self, project_id: &str, affected_user_ids: &[Uuid]) -> usize {
        let sent = self
            .stop_project_runtime_with_reason(
                project_id,
                "Project was permanently deleted from the APAS server".to_string(),
            )
            .await;
        let session_ids = self
            .session_projects
            .iter()
            .filter(|entry| entry.value().as_str() == project_id)
            .map(|entry| *entry.key())
            .collect::<Vec<_>>();
        let session_set = session_ids.iter().copied().collect::<HashSet<_>>();

        for session_id in &session_ids {
            self.sessions.remove(session_id);
            self.session_projects.remove(session_id);
            self.recent_input_ids.remove(session_id);
        }
        self.pending_pane_reboots
            .retain(|(session_id, _), _| !session_set.contains(session_id));
        self.pending_terminal_transcript_echoes
            .retain(|(session_id, _), _| !session_set.contains(session_id));
        let terminal_keys = self
            .terminal_states
            .iter()
            .filter(|entry| session_set.contains(&entry.key().0))
            .map(|entry| *entry.key())
            .collect::<Vec<_>>();
        for key in terminal_keys {
            self.terminal_states.remove(&key);
        }
        for mut tracked in self.cli_sessions.iter_mut() {
            tracked.retain(|session_id| !session_set.contains(session_id));
        }
        for user_id in affected_user_ids {
            self.shared_project_refs.remove(user_id);
        }
        sent
    }

    pub async fn broadcast_project_policy(
        &self,
        project_id: &str,
        policy: shared::EffectiveProjectPolicy,
    ) {
        let session_ids = self
            .session_projects
            .iter()
            .filter(|entry| entry.value().as_str() == project_id)
            .map(|entry| *entry.key())
            .collect::<Vec<_>>();
        for session_id in session_ids {
            let noncompliant_pane_ids = self
                .sessions
                .get(&session_id)
                .map(|session| {
                    session
                        .panes
                        .iter()
                        // Only the launch profile counts. `team_available`
                        // and a pane's `managed` marker are leftovers of the
                        // removed team mode and decide nothing.
                        .filter(|pane| {
                            !policy.allows(pane.kind, pane.provider, pane.model.as_deref())
                        })
                        .map(|pane| pane.pane_id)
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let _ = self
                .route_to_cli(
                    &session_id,
                    ServerToCli::ProjectPolicy {
                        session_id,
                        policy: policy.clone(),
                    },
                )
                .await;
            let _ = self
                .route_to_web(
                    &session_id,
                    ServerToWeb::ProjectPolicyChanged {
                        session_id,
                        policy: policy.clone(),
                        noncompliant_pane_ids,
                    },
                )
                .await;
        }
    }

    /// Relay a daemon's create-instance result to the owning user's web clients
    /// as a `ServerToWeb::ProjectInstanceCreated` toast (a create can succeed or
    /// fail before any project_id exists, so the generic Machines refresh can't
    /// convey it). Best-effort via try_send; dropped messages are acceptable.
    pub fn relay_project_instance_created(
        &self,
        machine_id: &Uuid,
        request_id: Option<String>,
        project_id: Option<String>,
        error: Option<String>,
    ) {
        let Some(owner) = self.daemon_users.get(machine_id).map(|e| *e) else {
            return;
        };
        let msg = ServerToWeb::ProjectInstanceCreated {
            machine_id: *machine_id,
            request_id,
            project_id,
            error,
        };
        for web_entry in self.web_users.iter() {
            if *web_entry.value() != owner {
                continue;
            }
            if let Some(sender) = self.web_senders.get(web_entry.key()) {
                let _ = sender.try_send(msg.clone());
            }
        }
    }

    pub fn relay_project_instance_created_to_user(
        &self,
        user_id: &Uuid,
        machine_id: &Uuid,
        request_id: Option<String>,
        project_id: Option<String>,
        error: Option<String>,
    ) {
        let msg = ServerToWeb::ProjectInstanceCreated {
            machine_id: *machine_id,
            request_id,
            project_id,
            error,
        };
        for web_entry in self.web_users.iter() {
            if *web_entry.value() == *user_id {
                if let Some(sender) = self.web_senders.get(web_entry.key()) {
                    let _ = sender.try_send(msg.clone());
                }
            }
        }
    }

    pub(crate) fn set_project_machine_preferences(
        &self,
        owner: Uuid,
        preferences: HashMap<String, Uuid>,
    ) {
        self.project_machine_preferences.insert(owner, preferences);
    }

    pub(crate) fn set_project_preferred_machine(
        &self,
        owner: Uuid,
        project_id: String,
        machine_id: Uuid,
    ) {
        self.project_machine_preferences
            .entry(owner)
            .or_default()
            .insert(project_id, machine_id);
    }

    pub(crate) fn apply_project_machine_preferences(
        &self,
        machine_id: &Uuid,
        projects: &mut [MachineProjectInfo],
    ) {
        let preferences = self
            .daemon_owner(machine_id)
            .and_then(|owner| self.project_machine_preferences.get(&owner));
        for project in projects {
            // Always overwrite the wire field, including when no preference exists.
            project.preferred_machine_id = preferences
                .as_ref()
                .and_then(|preferences| preferences.get(&project.project_id).copied());
        }
    }

    pub fn get_machines_for_user(&self, user_id: &Uuid) -> Vec<MachineWithProjects> {
        let owned: Vec<(Uuid, MachineInfo)> = self
            .machine_infos
            .iter()
            .filter(|entry| {
                self.daemon_users
                    .get(entry.key())
                    .map(|owner| *owner == *user_id)
                    .unwrap_or(false)
            })
            .map(|entry| (*entry.key(), entry.value().clone()))
            .collect();
        if owned.is_empty() {
            return Vec::new();
        }
        let running = self.running_instances();
        owned
            .into_iter()
            .map(|(machine_id, machine)| {
                self.build_machine_with_projects(machine_id, &machine, &running)
            })
            .collect()
    }

    /// Authenticated account that owns a connected daemon. Callers must still
    /// apply persisted cluster membership and project-placement checks.
    pub fn daemon_owner(&self, machine_id: &Uuid) -> Option<Uuid> {
        self.daemon_users.get(machine_id).map(|owner| *owner)
    }

    fn build_machine_with_projects(
        &self,
        machine_id: Uuid,
        machine: &MachineInfo,
        running: &[instances::RunningInstance],
    ) -> MachineWithProjects {
        let mut projects = self
            .machine_projects
            .get(&machine_id)
            .map(|p| p.clone())
            .unwrap_or_default();
        self.apply_project_machine_preferences(&machine_id, &mut projects);

        // Enrich is_running from every attached instance on this machine, not
        // only each session's primary.
        for project in &mut projects {
            if !project.is_running
                && running
                    .iter()
                    .any(|instance| instance.runs(&machine_id, &machine.hostname, project))
            {
                project.is_running = true;
            }
        }

        let (daemon_connected, project_instances_available) =
            self.machine_instance_support(&machine_id);
        MachineWithProjects {
            machine: machine.clone(),
            projects,
            cluster_owner_user_id: self
                .daemon_owner(&machine_id)
                .map(|owner| owner.to_string()),
            cluster_access: shared::MachineClusterAccess::Owner,
            shared_provisioning_available: self.daemon_supports_capability(
                &machine_id,
                shared::SHARED_PROJECT_PROVISIONING_CAPABILITY,
            ),
            local_project_registration_available: self.is_daemon_connected(&machine_id)
                && self.daemon_supports_capability(
                    &machine_id,
                    shared::LOCAL_PROJECT_REGISTRATION_CAPABILITY,
                ),
            project_instances_available,
            daemon_connected,
        }
    }

    pub fn get_machines_for_project_refs(
        &self,
        host_path_refs: &HashSet<(String, String)>,
        wildcard_paths: &HashSet<String>,
    ) -> Vec<MachineWithProjects> {
        if host_path_refs.is_empty() && wildcard_paths.is_empty() {
            return Vec::new();
        }

        // Collect working dirs of every attached instance grouped by hostname.
        let mut active_dirs_by_host: HashMap<String, HashSet<String>> = HashMap::new();
        for instance in self.running_instances() {
            if let (Some(hostname), Some(working_dir)) = (&instance.hostname, &instance.working_dir)
            {
                active_dirs_by_host
                    .entry(normalize_machine_hostname(hostname))
                    .or_default()
                    .insert(normalize_project_path(working_dir));
            }
        }

        self.machine_infos
            .iter()
            .filter_map(|entry| {
                let machine_id = *entry.key();
                let mut machine = entry.value().clone();
                // Project-share viewers do not gain machine-owner provider
                // configuration or credential visibility.
                machine.deepseek_backend = None;
                let host_key = normalize_machine_hostname(&machine.hostname);

                let mut projects = self
                    .machine_projects
                    .get(&machine_id)
                    .map(|p| p.clone())
                    .unwrap_or_default();
                self.apply_project_machine_preferences(&machine_id, &mut projects);

                // Enrich running status from active sessions.
                if let Some(active_dirs) = active_dirs_by_host.get(&host_key) {
                    for project in &mut projects {
                        if !project.is_running
                            && active_dirs.contains(&normalize_project_path(&project.path))
                        {
                            project.is_running = true;
                        }
                    }
                }

                projects.retain(|project| {
                    let path_key = normalize_project_path(&project.path);
                    wildcard_paths.contains(&path_key)
                        || host_path_refs.contains(&(host_key.clone(), path_key))
                });

                if projects.is_empty() {
                    None
                } else {
                    let (daemon_connected, project_instances_available) =
                        self.machine_instance_support(&machine_id);
                    Some(MachineWithProjects {
                        machine,
                        projects,
                        cluster_owner_user_id: self
                            .daemon_owner(&machine_id)
                            .map(|owner| owner.to_string()),
                        cluster_access: shared::MachineClusterAccess::Member,
                        shared_provisioning_available: false,
                        local_project_registration_available: false,
                        project_instances_available,
                        daemon_connected,
                    })
                }
            })
            .collect()
    }

    fn get_redacted_shared_cluster_machines(
        &self,
        access: &HashMap<Uuid, HashSet<String>>,
    ) -> Vec<MachineWithProjects> {
        access
            .iter()
            .filter_map(|(machine_id, project_ids)| {
                let mut machine = self.machine_infos.get(machine_id)?.clone();
                machine.deepseek_backend = None;
                let mut projects = self
                    .machine_projects
                    .get(machine_id)
                    .map(|projects| projects.clone())
                    .unwrap_or_default();
                projects.retain(|project| project_ids.contains(&project.project_id));
                self.apply_project_machine_preferences(machine_id, &mut projects);
                let (daemon_connected, project_instances_available) =
                    self.machine_instance_support(machine_id);
                Some(MachineWithProjects {
                    machine,
                    projects,
                    cluster_owner_user_id: self
                        .daemon_owner(machine_id)
                        .map(|owner| owner.to_string()),
                    cluster_access: shared::MachineClusterAccess::Member,
                    shared_provisioning_available: self.daemon_supports_capability(
                        machine_id,
                        shared::SHARED_PROJECT_PROVISIONING_CAPABILITY,
                    ),
                    local_project_registration_available: false,
                    project_instances_available,
                    daemon_connected,
                })
            })
            .collect()
    }

    pub fn machine_project_matches_refs(
        &self,
        machine_id: &Uuid,
        project_id: &str,
        host_path_refs: &HashSet<(String, String)>,
        wildcard_paths: &HashSet<String>,
    ) -> bool {
        let Some(machine) = self.machine_infos.get(machine_id) else {
            return false;
        };
        let host_key = normalize_machine_hostname(&machine.hostname);

        let Some(projects) = self.machine_projects.get(machine_id) else {
            return false;
        };
        let Some(project) = projects.iter().find(|p| p.project_id == project_id) else {
            return false;
        };

        let path_key = normalize_project_path(&project.path);
        wildcard_paths.contains(&path_key) || host_path_refs.contains(&(host_key, path_key))
    }

    pub(crate) fn broadcast_machines_update_for_user(&self, user_id: &Uuid) {
        let mut machines = self.get_machines_for_user(user_id);
        // Union with shared-project-access machines so pushed broadcasts match
        // what `list_accessible_machines_for_user` returns on explicit refresh;
        // otherwise the heartbeat-driven push would drop teammate machines and
        // the UI would visibly flap between refresh and heartbeat.
        if let Some(refs_entry) = self.shared_project_refs.get(user_id) {
            let (host_path_refs, wildcard_paths) = refs_entry.value();
            if !host_path_refs.is_empty() || !wildcard_paths.is_empty() {
                let owner_ids: HashSet<Uuid> =
                    machines.iter().map(|m| m.machine.machine_id).collect();
                for machine in self.get_machines_for_project_refs(host_path_refs, wildcard_paths) {
                    if !owner_ids.contains(&machine.machine.machine_id) {
                        machines.push(machine);
                    }
                }
            }
        }
        if let Some(access) = self.shared_cluster_machine_access.get(user_id) {
            let existing: HashSet<Uuid> = machines
                .iter()
                .map(|machine| machine.machine.machine_id)
                .collect();
            for machine in self.get_redacted_shared_cluster_machines(access.value()) {
                if !existing.contains(&machine.machine.machine_id) {
                    machines.push(machine);
                }
            }
        }
        self.fill_machines_open_state(user_id, &mut machines);
        let msg = ServerToWeb::Machines { machines };

        for web_entry in self.web_users.iter() {
            if *web_entry.value() != *user_id {
                continue;
            }
            let connection_id = *web_entry.key();
            if let Some(sender) = self.web_senders.get(&connection_id) {
                // Use try_send to avoid blocking and unbounded task spawning.
                // Dropping a periodic broadcast message is acceptable.
                let _ = sender.try_send(msg.clone());
            }
        }
    }

    // Web client management
    pub fn register_web(&self, connection_id: Uuid, sender: mpsc::Sender<ServerToWeb>) {
        self.web_senders.insert(connection_id, sender);
        tracing::info!("Web client registered: {}", connection_id);
    }

    pub fn set_web_user(&self, connection_id: Uuid, user_id: Uuid) {
        if self
            .get_web_user(&connection_id)
            .is_some_and(|previous| previous != user_id)
        {
            self.clear_local_project_requests_for_web(&connection_id);
        }
        self.web_users.insert(connection_id, user_id);
    }

    /// The authenticated user behind a web connection, if any. Lets control
    /// handlers re-check session access (and auto-attach) without threading
    /// `user_id` through every call site.
    pub fn get_web_user(&self, connection_id: &Uuid) -> Option<Uuid> {
        self.web_users.get(connection_id).map(|e| *e.value())
    }

    pub fn unregister_web(&self, connection_id: &Uuid) {
        self.web_senders.remove(connection_id);
        self.web_users.remove(connection_id);
        self.web_capabilities.remove(connection_id);
        self.forget_codex_viewer(connection_id);
        self.clear_local_project_requests_for_web(connection_id);
        // Remove this connection from any sessions it was viewing
        for mut session in self.sessions.iter_mut() {
            session.web_connection_ids.retain(|id| id != connection_id);
        }
        tracing::info!("Web client unregistered: {}", connection_id);
    }

    // Session management
    pub fn create_session(&self, session_id: Uuid, user_id: Uuid, web_connection_id: Uuid) {
        let mut state = SessionState::empty(session_id, user_id);
        state.web_connection_ids.push(web_connection_id);
        self.sessions.insert(session_id, state);
        tracing::info!("Session created: {}", session_id);
    }

    /// The legacy web-started session: attach `cli_id` as an instance that
    /// reported no machine. It takes the place of another such CLI, as it
    /// always did, but never of a capable instance, which nothing shows to be
    /// on the same machine.
    pub fn assign_cli_to_session(&self, session_id: &Uuid, cli_id: Uuid) -> bool {
        if !self.sessions.contains_key(session_id) {
            return false;
        }
        match self.attach_instance_state(*session_id, cli_id, None, None, None) {
            AttachOutcome::Attached { .. } => {
                tracing::info!("CLI {} assigned to session {}", cli_id, session_id);
                self.broadcast_session_instances(session_id);
                self.broadcast_pane_autopilot(session_id, None);
                self.report_session_open_state(session_id);
                true
            }
            AttachOutcome::Rejected { reason } => {
                tracing::warn!("CLI {} not assigned to session {}: {}", cli_id, session_id, reason);
                false
            }
        }
    }

    /// Attach a CLI that reported no machine, the way every CLI attached
    /// before project instances. Real `SessionStart`s go through
    /// [`Self::attach_cli_instance`], which also takes the machine.
    #[cfg(test)]
    pub fn create_cli_session(
        &self,
        session_id: Uuid,
        cli_id: Uuid,
        working_dir: Option<String>,
        hostname: Option<String>,
    ) {
        if let AttachOutcome::Rejected { reason } =
            self.attach_cli_instance(session_id, cli_id, None, working_dir, hostname)
        {
            tracing::warn!("CLI {} not attached to session {}: {}", cli_id, session_id, reason);
        }
    }

    fn broadcast_session_presence(&self, session_id: &Uuid, has_active_cli: bool) {
        let web_ids = self
            .sessions
            .get(session_id)
            .map(|session| session.web_connection_ids.clone())
            .unwrap_or_default();
        let message = ServerToWeb::SessionAttached {
            session_id: *session_id,
            has_active_cli,
        };
        for web_id in web_ids {
            if let Some(sender) = self.web_senders.get(&web_id) {
                let _ = sender.try_send(message.clone());
            }
        }
    }

    /// Attach a web client to an existing session (to observe CLI output)
    /// If the session doesn't exist in memory, creates it (for reconnection scenarios)
    ///
    /// `cli_client_id` is ignored. Callers pass the CLI the session's database
    /// row names, at best the primary instance's, and re-pointing the session
    /// at it on every attach would hand the primary's role, and every control
    /// that names no machine, to whatever connection the row last recorded.
    /// The session's attached instances are the authority; a CLI attaches
    /// only through its own `SessionStart`.
    pub fn attach_web_to_session(
        &self,
        session_id: &Uuid,
        web_connection_id: Uuid,
        cli_client_id: Option<Uuid>,
    ) -> bool {
        // Multi-attach: leave any previously-attached sessions alone so the
        // web client keeps receiving stream_messages for all of them in
        // parallel. The client routes per-session into its sessionCache so
        // background tabs stay live. Disconnect (`unregister_web`) handles
        // the cleanup wholesale, so we don't leak attachments across page
        // reloads.

        // Find or create the session in one step. A separate miss-then-insert
        // let an instance's `SessionStart` attach in between, and the insert
        // then replaced its session with an empty one: the instance's frames
        // were dropped as coming from no instance until its connection
        // closed, since nothing attaches it again. A session not in memory
        // only means the server restarted or nothing has touched it since.
        let mut created = false;
        let mut session = self.sessions.entry(*session_id).or_insert_with(|| {
            created = true;
            SessionState::empty(*session_id, Uuid::nil())
        });
        if !session.web_connection_ids.contains(&web_connection_id) {
            session.web_connection_ids.push(web_connection_id);
        }
        let viewers = session.web_connection_ids.len();
        drop(session);
        if created {
            tracing::info!(
                "Created session {} in memory for web attach (recorded cli: {:?})",
                session_id,
                cli_client_id
            );
        }
        tracing::info!(
            "Web client {} attached to session {} (total viewers: {})",
            web_connection_id,
            session_id,
            viewers
        );
        true
    }

    /// Is this web connection currently attached to the given session?
    /// Used to validate `WebToServer` messages that carry an explicit
    /// session_id — without this gate, a connection could route input to
    /// sessions it never asked to observe (and that the user-access check
    /// at attach time vouched for).
    pub fn is_web_attached_to_session(&self, session_id: &Uuid, web_connection_id: &Uuid) -> bool {
        self.sessions
            .get(session_id)
            .map(|s| s.web_connection_ids.contains(web_connection_id))
            .unwrap_or(false)
    }

    /// Get the active session for a CLI client
    pub fn get_cli_active_session(&self, cli_id: &Uuid) -> Option<Uuid> {
        self.cli_sessions
            .get(cli_id)
            .and_then(|sessions| sessions.last().copied())
    }

    /// Get all session IDs for a CLI client
    pub fn get_cli_session_ids(&self, cli_id: &Uuid) -> Vec<Uuid> {
        self.cli_sessions
            .get(cli_id)
            .map(|sessions| sessions.clone())
            .unwrap_or_default()
    }

    pub fn get_session(&self, session_id: &Uuid) -> Option<SessionState> {
        self.sessions.get(session_id).map(|s| SessionState {
            session_id: s.session_id,
            user_id: s.user_id,
            cli_client_id: s.cli_client_id,
            web_connection_ids: s.web_connection_ids.clone(),
            is_paused: s.is_paused,
            panes: s.panes.clone(),
            pane_statuses: s.pane_statuses.clone(),
            pane_idle_since: s.pane_idle_since.clone(),
            pane_autopilot: s.pane_autopilot.clone(),
            autopilot_prompts: s.autopilot_prompts.clone(),
            autopilot_prompts_reports: s.autopilot_prompts_reports.clone(),
            project_goal: s.project_goal.clone(),
            working_dir: s.working_dir.clone(),
            hostname: s.hostname.clone(),
            machine_id: s.machine_id,
            instances: s.instances.clone(),
            roster_seeded: s.roster_seeded,
            roster_unreadable: s.roster_unreadable,
            pane_reservations: s.pane_reservations.clone(),
            forgotten_panes: s.forgotten_panes.clone(),
            forgotten_panes_loaded: s.forgotten_panes_loaded,
        })
    }

    /// Cache the latest `project_goal.md` content for this session so we can
    /// replay it to newly-attaching web clients. Called from the CLI's

    /// Check if a session has an active CLI client connected: one of its
    /// attached instances whose connection is live and for which this is the
    /// CLI's current session.
    pub fn is_session_active(&self, session_id: &Uuid) -> bool {
        self.session_attachments(session_id).iter().any(|instance| {
            self.cli_senders.contains_key(&instance.cli_id)
                && self
                    .cli_sessions
                    .get(&instance.cli_id)
                    .is_some_and(|sessions| sessions.last() == Some(session_id))
        })
    }

    /// Update the pause state for a session
    pub fn set_session_paused(&self, session_id: &Uuid, is_paused: bool) {
        if let Some(mut session) = self.sessions.get_mut(session_id) {
            session.is_paused = is_paused;
        }
    }

    /// Get the pause state for a session
    pub fn is_session_paused(&self, session_id: &Uuid) -> bool {
        self.sessions
            .get(session_id)
            .map(|s| s.is_paused)
            .unwrap_or(false)
    }

    /// Check if a session exists in memory (for determining if DB fallback is needed)
    pub fn has_session_state(&self, session_id: &Uuid) -> bool {
        self.sessions.contains_key(session_id)
    }

    /// Replace the whole cached roster with `panes`, which tests set up
    /// rosters with. The server never does: a roster copied before the
    /// replacement can predate another machine's report and would undo it.
    /// An instance's report goes through [`Self::merge_instance_roster`], a
    /// web edit through [`Self::update_session_pane`] or
    /// [`Self::reorder_session_panes`], a saved roster through
    /// [`Self::hydrate_pane_roster`], and an inferred one through
    /// [`Self::seed_inferred_pane_roster`].
    #[cfg(test)]
    pub fn set_session_panes(&self, session_id: &Uuid, panes: Vec<PaneConfig>) {
        if let Some(mut session) = self.sessions.get_mut(session_id) {
            session.replace_roster(panes);
        }
    }

    /// Put the panes `pane_ids` lists first, in that order, and every other
    /// pane after them in its current order; return the roster. Done under
    /// the session's lock, so a roster report merging meanwhile is never
    /// undone by a copy read before it. `None` when the roster is not loaded,
    /// where an empty cache only means "not read yet": reordering and saving
    /// it would replace the persisted roster with nothing.
    pub fn reorder_session_panes(
        &self,
        session_id: &Uuid,
        pane_ids: &[u32],
    ) -> Option<Vec<PaneConfig>> {
        let mut session = self.sessions.get_mut(session_id)?;
        if !session.roster_seeded {
            return None;
        }
        let order: HashMap<u32, usize> = pane_ids
            .iter()
            .enumerate()
            .map(|(index, pane_id)| (*pane_id, index))
            .collect();
        let (mut ordered, remaining): (Vec<PaneConfig>, Vec<PaneConfig>) = session
            .panes
            .iter()
            .cloned()
            .partition(|pane| order.contains_key(&pane.pane_id));
        ordered.sort_by_key(|pane| order.get(&pane.pane_id).copied());
        session.panes = [ordered, remaining].concat();
        Some(session.panes.clone())
    }

    /// Apply `edit` to the pane `pane_id` and return the roster, or `None`
    /// when the roster does not list that pane. Done in place under the
    /// session's lock, as [`Self::reorder_session_panes`] is: a web edit that
    /// read a copy and replaced the roster with it undid any roster report
    /// merged in between, such as another machine's new tab.
    pub fn update_session_pane(
        &self,
        session_id: &Uuid,
        pane_id: u32,
        edit: impl FnOnce(&mut PaneConfig),
    ) -> Option<Vec<PaneConfig>> {
        let mut session = self.sessions.get_mut(session_id)?;
        let pane = session
            .panes
            .iter_mut()
            .find(|pane| pane.pane_id == pane_id)?;
        edit(pane);
        // A tab switched to another provider has no autopilot left to show,
        // and what its OMP agent last reported must not come back if the tab
        // is switched to OMP again.
        if !autopilot::is_autopilot_tab(pane) {
            session.pane_autopilot.remove(&pane_id);
        }
        Some(session.panes.clone())
    }

    /// The cached roster to save, or `None` to save nothing: when the session
    /// is not in memory, so a save never recreates a deleted session's
    /// directory with an empty one, and while the roster is not seeded. An
    /// unseeded roster is at most what instances reported since `panes.json`
    /// failed to read, and saving it would replace every stopped machine's
    /// tabs the file holds.
    pub fn pane_roster_snapshot(&self, session_id: &Uuid) -> Option<Vec<PaneConfig>> {
        self.sessions
            .get(session_id)
            .filter(|session| session.roster_seeded)
            .map(|session| session.panes.clone())
    }

    /// Drop a machine that will not come back from the roster: the panes
    /// tagged `machine_id`, and the untagged panes attributed to `hostname`,
    /// its host. Returns the removed pane ids.
    ///
    /// Refused while that machine runs an instance, which is authoritative
    /// for its own panes and would report them again. So is an instance
    /// without the capability on that host, which may be that machine under
    /// an older CLI: it reports its panes untagged, attributed to its host. A
    /// capable instance on another machine of the same name does not count,
    /// since it reports its own panes tagged. The check and the removal share
    /// the session's lock, so an instance attaching meanwhile cannot have its
    /// fresh report erased.
    ///
    /// A roster that is not loaded is left alone rather than saved as empty.
    /// Statuses, idle times, retained terminals, in-flight reboots and
    /// pending decisions of the removed panes go with them. Their ids are
    /// recorded as forgotten, not freed: the machine keeps its tabs and
    /// reports them again if it runs the project again, and a newer tab given
    /// one of their ids meanwhile would have it dropped as another machine's.
    pub fn forget_machine_panes(
        &self,
        session_id: &Uuid,
        machine_id: Uuid,
        hostname: Option<&str>,
    ) -> Result<Vec<u32>, ForgetRefused> {
        let host = hostname
            .map(normalize_machine_hostname)
            .filter(|host| !host.is_empty());
        let on_host = |candidate: Option<&str>| {
            host.as_deref().is_some_and(|host| {
                candidate.is_some_and(|candidate| normalize_machine_hostname(candidate) == host)
            })
        };
        let removed = {
            let Some(mut session) = self.sessions.get_mut(session_id) else {
                return Ok(Vec::new());
            };
            if let Some(running) = session.instances.iter().find(|instance| {
                instance.machine_id == Some(machine_id)
                    || (!instance.capable && on_host(instance.hostname.as_deref()))
            }) {
                return Err(ForgetRefused {
                    hostname: running.hostname.clone(),
                });
            }
            if !session.roster_seeded {
                return Ok(Vec::new());
            }
            let (removed, kept): (Vec<PaneConfig>, Vec<PaneConfig>) = session
                .panes
                .iter()
                .cloned()
                .partition(|pane| match pane.machine_id {
                    Some(owner) => owner == machine_id,
                    None => on_host(pane.hostname.as_deref()),
                });
            if removed.is_empty() {
                return Ok(Vec::new());
            }
            session.replace_roster(kept);
            for pane in &removed {
                session.forgotten_panes.insert(pane.pane_id, pane.machine_id);
            }
            removed
                .into_iter()
                .map(|pane| pane.pane_id)
                .collect::<Vec<_>>()
        };
        for pane_id in &removed {
            self.terminal_states.remove(&(*session_id, *pane_id));
            self.pending_pane_reboots.remove(&(*session_id, *pane_id));
        }
        self.pending_decisions
            .retain(|(decision_session, _), decision| {
                decision_session != session_id
                    || !decision
                        .pane_id
                        .is_some_and(|pane_id| removed.contains(&pane_id))
            });
        Ok(removed)
    }

    /// Get cached pane configurations for a session
    pub fn get_session_panes(&self, session_id: &Uuid) -> Vec<PaneConfig> {
        self.sessions
            .get(session_id)
            .map(|s| s.panes.clone())
            .unwrap_or_default()
    }

    /// Snapshot an existing pane before asking the CLI to reboot it. The CLI
    /// currently realizes reboot as two events (close, then add), so this lets
    /// the server distinguish that transient close from an intentional remove.
    pub fn begin_pane_reboot(&self, session_id: &Uuid, pane_id: u32) -> bool {
        let Some((original_index, pane)) = self.sessions.get(session_id).and_then(|session| {
            session
                .panes
                .iter()
                .enumerate()
                .find(|(_, pane)| pane.pane_id == pane_id)
                .map(|(index, pane)| (index, pane.clone()))
        }) else {
            return false;
        };
        self.pending_pane_reboots.insert(
            (*session_id, pane_id),
            PendingPaneReboot {
                pane,
                original_index,
                registered_at: Instant::now(),
            },
        );
        true
    }

    /// Stop treating an absent pane as a reboot transition, for example when
    /// the reboot command could not be routed or the user explicitly removes
    /// the pane before the replacement arrives.
    pub fn cancel_pane_reboot(&self, session_id: &Uuid, pane_id: u32) {
        self.pending_pane_reboots.remove(&(*session_id, pane_id));
    }

    /// Cache the latest pane status so it can be replayed when a web client
    /// re-attaches. `None` status clears the cache entry (pane is idle).
    pub fn set_pane_status(
        &self,
        session_id: &Uuid,
        pane_type: PaneType,
        pane_id: u32,
        status: Option<String>,
    ) {
        if let Some(mut session) = self.sessions.get_mut(session_id) {
            match status {
                Some(s) => {
                    session.pane_statuses.insert(pane_id, (pane_type, s));
                    session.pane_idle_since.remove(&pane_id);
                }
                None => {
                    let was_working = session.pane_statuses.remove(&pane_id).is_some();
                    if was_working || !session.pane_idle_since.contains_key(&pane_id) {
                        session
                            .pane_idle_since
                            .insert(pane_id, chrono::Utc::now().to_rfc3339());
                    }
                }
            }
        }
    }

    /// Get cached pane statuses for replay on web re-attach.
    pub fn get_pane_statuses(&self, session_id: &Uuid) -> Vec<(PaneType, u32, String)> {
        self.sessions
            .get(session_id)
            .map(|s| {
                s.pane_statuses
                    .iter()
                    .map(|(pane_id, (pane_type, status))| (*pane_type, *pane_id, status.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Get idle-transition timestamps for session-list ranking.
    pub fn get_pane_idle_since(&self, session_id: &Uuid) -> HashMap<u32, String> {
        self.sessions
            .get(session_id)
            .map(|session| session.pane_idle_since.clone())
            .unwrap_or_default()
    }

    // Message routing
    pub async fn send_to_cli(&self, cli_id: &Uuid, msg: ServerToCli) -> bool {
        // Clone sender and drop DashMap Ref before awaiting to prevent deadlock.
        // Holding the Ref across .await would block DashMap write operations
        // (e.g., unregister_cli) on the same shard, freezing the server.
        let sender = self.cli_senders.get(cli_id).map(|s| s.clone());
        if let Some(sender) = sender {
            matches!(
                tokio::time::timeout(Duration::from_secs(5), sender.send(msg)).await,
                Ok(Ok(()))
            )
        } else {
            false
        }
    }

    pub async fn send_to_web(&self, connection_id: &Uuid, msg: ServerToWeb) -> bool {
        // Clone sender and drop DashMap Ref before awaiting to prevent deadlock.
        let sender = self.web_senders.get(connection_id).map(|s| s.clone());
        if let Some(sender) = sender {
            matches!(
                tokio::time::timeout(Duration::from_secs(5), sender.send(msg)).await,
                Ok(Ok(()))
            )
        } else {
            false
        }
    }

    /// [`Self::send_to_web`] for a frame that reports state a broadcast also
    /// sends, such as a replay after attach. The frame is built only once the
    /// connection has room for it, and queued with nothing awaited between
    /// reading that state and queuing it. A change broadcast meanwhile, with
    /// `try_send`, is then either already in what `build` reads or queued
    /// after it, and never overtaken by an older copy. Nothing is queued when
    /// `build` returns `None`. False when the connection is gone, or stalled
    /// for as long as `send_to_web` waits.
    pub async fn send_to_web_with(
        &self,
        connection_id: &Uuid,
        build: impl FnOnce() -> Option<ServerToWeb>,
    ) -> bool {
        let sender = self.web_senders.get(connection_id).map(|s| s.clone());
        let Some(sender) = sender else {
            return false;
        };
        let Ok(Ok(permit)) = tokio::time::timeout(Duration::from_secs(5), sender.reserve()).await
        else {
            return false;
        };
        match build() {
            Some(msg) => {
                permit.send(msg);
                true
            }
            None => false,
        }
    }

    /// Route a message to the session's instance(s) by its scope; see
    /// [`Self::route_to_cli_by_scope`]. True when at least one instance took
    /// it.
    pub async fn route_to_cli(&self, session_id: &Uuid, msg: ServerToCli) -> bool {
        let outcome = self.route_to_cli_by_scope(session_id, msg).await;
        match &outcome {
            CliRouteOutcome::Delivered(_) => {}
            CliRouteOutcome::MachineNotRunning {
                machine_id,
                hostname,
            } => tracing::warn!(
                %session_id,
                ?machine_id,
                host = hostname.as_deref().unwrap_or("unknown"),
                "route_to_cli: the target machine is not running this project"
            ),
            CliRouteOutcome::NoInstance => {
                tracing::warn!("route_to_cli: session {} has no attached instance", session_id)
            }
            CliRouteOutcome::Undelivered => tracing::warn!(
                "route_to_cli: session {} instance did not take the message",
                session_id
            ),
        }
        outcome.delivered()
    }

    pub async fn route_to_web(&self, session_id: &Uuid, msg: ServerToWeb) -> bool {
        self.route_to_web_now(session_id, msg)
    }

    /// [`Self::route_to_web`] for callers that are not async. It never waits:
    /// every send is a `try_send`.
    pub(crate) fn route_to_web_now(&self, session_id: &Uuid, msg: ServerToWeb) -> bool {
        // Which machines own the project's tabs is read from its roster, and
        // every change of the roster is told to its viewers with this frame.
        // Their parts follow it.
        let roster_changed = matches!(msg, ServerToWeb::PaneList { .. });
        let sent = self.route_to_session_viewers(session_id, msg);
        if roster_changed {
            self.report_session_open_state(session_id);
        }
        sent
    }

    fn route_to_session_viewers(&self, session_id: &Uuid, msg: ServerToWeb) -> bool {
        if let Some(session) = self.sessions.get(session_id) {
            if session.web_connection_ids.is_empty() {
                tracing::debug!("No web clients attached to session {}", session_id);
                return false;
            }
            let web_ids = session.web_connection_ids.clone();
            drop(session); // Release lock before sending
            let mut any_sent = false;
            for web_id in &web_ids {
                tracing::debug!(
                    "Routing message to web client {} for session {}",
                    web_id,
                    session_id
                );
                // try_send, never await: one stale connection with a full
                // queue (e.g. backgrounded phone with a dead TCP) used to
                // block every broadcast for the 5s send timeout, delaying
                // user_input echoes past the web client's 3s retransmit
                // deadline — the cause of duplicate stored inputs. Dropping
                // a frame for a backlogged client is safe: it repairs via
                // the watermark catchup on reconnect/visibility.
                let sender = self.web_senders.get(web_id).map(|s| s.clone());
                let Some(sender) = sender else { continue };
                match sender.try_send(msg.clone()) {
                    Ok(()) => any_sent = true,
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        tracing::warn!(
                            "Web client {} send queue full — dropping broadcast for session {}",
                            web_id,
                            session_id
                        );
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {}
                }
            }
            return any_sent;
        } else {
            tracing::debug!("Session {} not found for routing", session_id);
        }
        false
    }

    // Get available CLI clients for a user
    pub fn get_online_cli_ids(&self) -> Vec<Uuid> {
        self.cli_senders.iter().map(|r| *r.key()).collect()
    }

    /// Get CLI clients info for the web UI (all clients)
    pub fn get_cli_clients_info(&self) -> Vec<CliClientInfo> {
        self.cli_senders
            .iter()
            .map(|entry| {
                let cli_id = *entry.key();
                // Get active session for this CLI
                let active_session = self.get_cli_active_session(&cli_id);
                let is_busy = active_session.is_some();

                CliClientInfo {
                    id: cli_id,
                    name: None, // CLI name not tracked yet
                    status: if is_busy {
                        CliClientStatus::Busy
                    } else {
                        CliClientStatus::Online
                    },
                    last_seen: Some(chrono::Utc::now()),
                    version: self.cli_versions.get(&cli_id).map(|v| v.clone()),
                    active_session,
                }
            })
            .collect()
    }

    /// Get CLI clients info for a specific user
    pub fn get_cli_clients_info_for_user(&self, user_id: &Uuid) -> Vec<CliClientInfo> {
        self.cli_senders
            .iter()
            .filter(|entry| {
                // Only include CLIs owned by this user
                self.cli_users
                    .get(entry.key())
                    .map(|u| *u == *user_id)
                    .unwrap_or(false)
            })
            .map(|entry| {
                let cli_id = *entry.key();
                // Get active session for this CLI
                let active_session = self.get_cli_active_session(&cli_id);
                let is_busy = active_session.is_some();

                CliClientInfo {
                    id: cli_id,
                    name: None, // CLI name not tracked yet
                    status: if is_busy {
                        CliClientStatus::Busy
                    } else {
                        CliClientStatus::Online
                    },
                    last_seen: Some(chrono::Utc::now()),
                    version: self.cli_versions.get(&cli_id).map(|v| v.clone()),
                    active_session,
                }
            })
            .collect()
    }

    /// Broadcast CLI clients list to all connected web clients (filtered per user)
    fn broadcast_cli_clients_update(&self) {
        // Build a per-user cache to avoid recomputing for each web connection
        let mut user_msgs: std::collections::HashMap<Uuid, ServerToWeb> =
            std::collections::HashMap::new();

        for web_entry in self.web_users.iter() {
            let connection_id = *web_entry.key();
            let user_id = *web_entry.value();
            let msg = user_msgs.entry(user_id).or_insert_with(|| {
                let clients = self.get_cli_clients_info_for_user(&user_id);
                ServerToWeb::CliClients { clients }
            });
            if let Some(sender) = self.web_senders.get(&connection_id) {
                let _ = sender.try_send(msg.clone());
            }
        }
    }

    /// Update usage limits for a CLI client and broadcast to the owning user's web clients
    pub fn update_usage_limits(&self, cli_id: Uuid, provider: Provider, limits: UsageLimits) {
        if shared::is_retired_provider(provider) {
            return;
        }
        self.cli_usage_limits
            .insert((cli_id, provider.clone()), limits.clone());

        // Only send to web clients belonging to the CLI's owner
        let owner = self.cli_users.get(&cli_id).map(|e| *e);
        let msg = ServerToWeb::UsageLimits {
            cli_client_id: cli_id,
            provider,
            limits,
        };

        if let Some(user_id) = owner {
            for web_entry in self.web_users.iter() {
                if *web_entry.value() != user_id {
                    continue;
                }
                if let Some(sender) = self.web_senders.get(web_entry.key()) {
                    let _ = sender.try_send(msg.clone());
                }
            }
        }
    }

    /// Get usage limits for a CLI client
    pub fn get_usage_limits(&self, cli_id: &Uuid, provider: Provider) -> Option<UsageLimits> {
        self.cli_usage_limits
            .get(&(*cli_id, provider))
            .map(|r| r.clone())
    }

    /// Get all usage limits for all CLI clients
    pub fn get_all_usage_limits(&self) -> Vec<(Uuid, Provider, UsageLimits)> {
        self.cli_usage_limits
            .iter()
            .map(|entry| (entry.key().0, entry.key().1.clone(), entry.value().clone()))
            .collect()
    }
}

#[cfg(test)]
mod pane_roster_pruning_tests {
    use super::*;

    fn pane(pane_id: u32) -> PaneConfig {
        PaneConfig {
            cli_task: None,
            pane_id,
            provider: shared::Provider::Claude,
            mode: shared::PaneMode::Interactive,
            kind: shared::PaneKind::Terminal,
            session_id: Uuid::new_v4(),
            is_paused: false,
            stop_requested: false,
            prompt: None,
            min_iteration_interval_minutes: None,
            label: None,
            model: None,
            effort: None,
            worktree_path: None,
            role: None,
            goal: None,
            backstory: None,
            plan_review_mode: shared::PlanReviewMode::default(),
            manual_mode: false,
            managed: false,
            machine_id: None,
            hostname: None,
            codex_instance: None,
        }
    }

    /// A closed pane must not leave its status behind.
    ///
    /// Status is what project lists, waiting-agent lists and pane summaries
    /// read to decide a pane is working. Left behind, a project whose last
    /// pane was closed keeps reporting work with no pane to attribute it to.
    #[test]
    fn closing_panes_drops_their_cached_status() {
        let manager = SessionManager::new();
        let session_id = Uuid::new_v4();
        manager.create_session(session_id, Uuid::new_v4(), Uuid::new_v4());
        manager.set_session_panes(&session_id, vec![pane(7), pane(9)]);

        manager.set_pane_status(&session_id, PaneType::default(), 7, Some("Working…".into()));
        manager.set_pane_status(&session_id, PaneType::default(), 9, Some("Working…".into()));
        assert_eq!(manager.get_pane_statuses(&session_id).len(), 2);

        // Close pane 7; pane 9 keeps its status.
        manager.set_session_panes(&session_id, vec![pane(9)]);
        let statuses = manager.get_pane_statuses(&session_id);
        assert_eq!(statuses.len(), 1, "the closed pane's status is dropped");
        assert_eq!(statuses[0].1, 9, "the surviving pane keeps its own");

        // Close the last one: nothing is left claiming to be working.
        manager.set_session_panes(&session_id, vec![]);
        assert!(
            manager.get_pane_statuses(&session_id).is_empty(),
            "a project with no panes reports no pane work"
        );
    }
}

#[cfg(test)]
mod project_goal_tests {
    use super::*;
}

impl Default for SessionManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_machine(machine_id: Uuid, hostname: &str) -> MachineInfo {
        MachineInfo {
            machine_id,
            hostname: hostname.to_string(),
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            daemon_version: None,
            deepseek_backend: None,
            last_seen: None,
            providers: None,
        }
    }

    fn test_project(project_id: &str, path: &str) -> MachineProjectInfo {
        MachineProjectInfo {
            project_id: project_id.to_string(),
            name: Some(project_id.to_string()),
            path: path.to_string(),
            preferred_machine_id: None,
            is_running: false,
            pid: None,
            memory_kb: None,
            last_error: None,
            git_remote: None,
            open_state: None,
            part: None,
            part_reason: None,
            other_hosts: Vec::new(),
        }
    }

    #[test]
    fn authoritative_preferences_survive_raw_heartbeats_in_every_machine_projection() {
        let mgr = SessionManager::new();
        let owner = Uuid::new_v4();
        let other_owner = Uuid::new_v4();
        let machine_id = Uuid::new_v4();
        let other_machine = Uuid::new_v4();
        let preferred = Uuid::new_v4();
        let forged = Uuid::new_v4();
        mgr.set_project_machine_preferences(
            owner,
            HashMap::from([("project".to_string(), preferred)]),
        );
        let mut raw = test_project("project", "/shared/project");
        raw.preferred_machine_id = Some(forged);
        for (id, user, host) in [
            (machine_id, owner, "owner-host"),
            (other_machine, other_owner, "other-host"),
        ] {
            let (tx, _rx) = mpsc::channel(16);
            mgr.register_daemon(id, user, tx, test_machine(id, host), vec![raw.clone()]);
        }
        let web = Uuid::new_v4();
        let (tx, mut rx) = mpsc::channel(16);
        mgr.register_web(web, tx);
        mgr.set_web_user(web, owner);
        for claimed in [None, Some(forged)] {
            raw.preferred_machine_id = claimed;
            raw.is_running = true;
            raw.pid = Some(123);
            mgr.update_daemon_projects(&machine_id, vec![raw.clone()]);
            let ServerToWeb::Machines { machines } = rx.try_recv().unwrap() else {
                panic!("expected synchronous inventory broadcast");
            };
            assert_eq!(
                machines[0].projects[0].preferred_machine_id,
                Some(preferred)
            );
            assert!(machines[0].projects[0].is_running);
            assert_eq!(machines[0].projects[0].pid, Some(123));
        }
        assert_eq!(
            mgr.get_machines_for_user(&other_owner)[0].projects[0].preferred_machine_id,
            None
        );
        let shared = mgr.get_machines_for_project_refs(
            &HashSet::new(),
            &HashSet::from(["/shared/project".to_string()]),
        );
        assert_eq!(shared.len(), 2);
        for machine in shared {
            assert_eq!(
                machine.projects[0].preferred_machine_id,
                (machine.machine.machine_id == machine_id).then_some(preferred)
            );
        }
        let redacted = mgr.get_redacted_shared_cluster_machines(&HashMap::from([(
            machine_id,
            HashSet::from(["project".to_string()]),
        )]));
        assert_eq!(
            redacted[0].projects[0].preferred_machine_id,
            Some(preferred)
        );
        mgr.set_project_machine_preferences(owner, HashMap::new());
        assert_eq!(
            mgr.get_machines_for_user(&owner)[0].projects[0].preferred_machine_id,
            None
        );
    }

    #[test]
    fn provider_availability_reaches_every_machine_projection_as_reported() {
        let mgr = SessionManager::new();
        let owner = Uuid::new_v4();
        let machine_id = Uuid::new_v4();
        let (tx, _daemon_rx) = mpsc::channel(16);
        // An older daemon reports nothing: unknown, not "none installed".
        mgr.register_daemon(
            machine_id,
            owner,
            tx,
            test_machine(machine_id, "mac-host"),
            vec![test_project("project", "/work/project")],
        );
        assert_eq!(mgr.get_machines_for_user(&owner)[0].machine.providers, None);

        let web = Uuid::new_v4();
        let (web_tx, mut web_rx) = mpsc::channel(16);
        mgr.register_web(web, web_tx);
        mgr.set_web_user(web, owner);
        let omp_missing = vec![shared::MachineProviderStatus {
            provider: Provider::Omp,
            installed: false,
            version: None,
            can_install: true,
        }];
        let mut machine = test_machine(machine_id, "mac-host");
        machine.providers = Some(omp_missing.clone());
        mgr.update_daemon_machine_info(&machine_id, machine);
        let ServerToWeb::Machines { machines } = web_rx.try_recv().unwrap() else {
            panic!("expected the machine update to be broadcast");
        };
        assert_eq!(machines[0].machine.providers, Some(omp_missing.clone()));
        assert_eq!(
            mgr.get_machines_for_user(&owner)[0].machine.providers,
            Some(omp_missing.clone())
        );
        // A project-share viewer loses the DeepSeek configuration, not the
        // availability a tab launched on this machine depends on.
        let shared = mgr.get_machines_for_project_refs(
            &HashSet::new(),
            &HashSet::from(["/work/project".to_string()]),
        );
        assert_eq!(shared[0].machine.providers, Some(omp_missing.clone()));
        let redacted = mgr.get_redacted_shared_cluster_machines(&HashMap::from([(
            machine_id,
            HashSet::from(["project".to_string()]),
        )]));
        assert_eq!(redacted[0].machine.providers, Some(omp_missing));

        // The latest report replaces the previous one as it is.
        let installed = vec![shared::MachineProviderStatus {
            provider: Provider::Omp,
            installed: true,
            version: Some("18.20.2".to_string()),
            can_install: true,
        }];
        let mut machine = test_machine(machine_id, "mac-host");
        machine.providers = Some(installed.clone());
        mgr.update_daemon_machine_info(&machine_id, machine);
        assert_eq!(
            mgr.get_machines_for_user(&owner)[0].machine.providers,
            Some(installed)
        );
    }

    fn sorted_pane_statuses(
        mgr: &SessionManager,
        session_id: &Uuid,
    ) -> Vec<(PaneType, u32, String)> {
        let mut statuses = mgr.get_pane_statuses(session_id);
        statuses.sort_by_key(|(_, pane_id, _)| *pane_id);
        statuses
    }

    fn test_pane_config(pane_id: u32) -> PaneConfig {
        PaneConfig {
            cli_task: None,
            pane_id,
            provider: Provider::Claude,
            mode: shared::PaneMode::Interactive,
            kind: shared::PaneKind::Terminal,
            session_id: Uuid::new_v4(),
            is_paused: false,
            stop_requested: false,
            prompt: None,
            min_iteration_interval_minutes: None,
            label: Some(format!("Pane {pane_id}")),
            model: None,
            effort: None,
            worktree_path: None,
            role: None,
            goal: None,
            backstory: None,
            plan_review_mode: shared::PlanReviewMode::default(),
            manual_mode: false,
            managed: false,
            machine_id: None,
            hostname: None,
            codex_instance: None,
        }
    }

    #[test]
    fn pane_reboot_never_removes_or_reorders_the_logical_pane() {
        let mgr = SessionManager::new();
        let sid = Uuid::new_v4();
        let cli = Uuid::new_v4();
        let (cli_tx, _cli_rx) = mpsc::channel(4);
        mgr.register_cli(cli, Uuid::new_v4(), cli_tx, None);
        mgr.create_cli_session(sid, cli, None, Some("host-a".to_string()));
        let original = vec![
            test_pane_config(30),
            test_pane_config(10),
            test_pane_config(20),
        ];
        let old_runtime_session = original[1].session_id;
        mgr.merge_instance_roster(&sid, &cli, original).unwrap();

        assert!(mgr.begin_pane_reboot(&sid, 10));
        let during_close = mgr
            .merge_instance_roster(&sid, &cli, vec![test_pane_config(20), test_pane_config(30)])
            .unwrap();
        assert_eq!(
            during_close
                .iter()
                .map(|pane| pane.pane_id)
                .collect::<Vec<_>>(),
            vec![30, 10, 20],
            "the transient close must keep the pane in its custom-order slot"
        );
        assert_eq!(during_close[1].session_id, old_runtime_session);

        let mut replacement = test_pane_config(10);
        replacement.label = None;
        let replacement_runtime_session = replacement.session_id;
        let after_add = mgr
            .merge_instance_roster(
                &sid,
                &cli,
                vec![replacement, test_pane_config(20), test_pane_config(30)],
            )
            .unwrap();
        assert_eq!(
            after_add
                .iter()
                .map(|pane| pane.pane_id)
                .collect::<Vec<_>>(),
            vec![30, 10, 20],
            "the replacement must return to the original slot"
        );
        assert_eq!(
            after_add[1].session_id, replacement_runtime_session,
            "the restored entry must use the replacement runtime configuration"
        );
        assert_ne!(after_add[1].session_id, old_runtime_session);
        assert!(
            !mgr.pending_pane_reboots.contains_key(&(sid, 10)),
            "observing the replacement completes the reboot transition"
        );
    }

    #[test]
    fn cancelling_pane_reboot_allows_an_intentional_remove() {
        let mgr = SessionManager::new();
        let sid = Uuid::new_v4();
        let cli = Uuid::new_v4();
        let (cli_tx, _cli_rx) = mpsc::channel(4);
        mgr.register_cli(cli, Uuid::new_v4(), cli_tx, None);
        mgr.create_cli_session(sid, cli, None, None);
        mgr.merge_instance_roster(&sid, &cli, vec![test_pane_config(1), test_pane_config(2)])
            .unwrap();

        assert!(mgr.begin_pane_reboot(&sid, 1));
        mgr.cancel_pane_reboot(&sid, 1);
        let panes = mgr
            .merge_instance_roster(&sid, &cli, vec![test_pane_config(2)])
            .unwrap();
        assert_eq!(
            panes.iter().map(|pane| pane.pane_id).collect::<Vec<_>>(),
            vec![2]
        );
    }

    #[test]
    fn input_id_dedup_remembers_and_caps() {
        let mgr = SessionManager::new();
        let sid = Uuid::new_v4();

        assert_eq!(mgr.seen_input_id(&sid, "a"), None);
        mgr.record_input_id(sid, "a".to_string(), "t1".to_string());
        assert_eq!(mgr.seen_input_id(&sid, "a").as_deref(), Some("t1"));
        // Different session is independent.
        assert_eq!(mgr.seen_input_id(&Uuid::new_v4(), "a"), None);

        // Ring is bounded: after 64 more inserts, "a" has been evicted.
        for i in 0..64 {
            mgr.record_input_id(sid, format!("id-{i}"), format!("t-{i}"));
        }
        assert_eq!(mgr.seen_input_id(&sid, "a"), None);
        assert_eq!(mgr.seen_input_id(&sid, "id-63").as_deref(), Some("t-63"));
    }

    #[test]
    fn terminal_transcript_echo_correlation_is_scoped_and_one_shot() {
        let mgr = SessionManager::new();
        let sid = Uuid::new_v4();
        let other_sid = Uuid::new_v4();

        mgr.expect_terminal_transcript_echo(sid, 9, "repeat me".to_string(), Some("first".into()));
        mgr.expect_terminal_transcript_echo(sid, 9, "repeat me".to_string(), Some("second".into()));

        assert!(mgr
            .consume_terminal_transcript_echo(&other_sid, 9, "repeat me")
            .is_none());
        assert!(mgr
            .consume_terminal_transcript_echo(&sid, 10, "repeat me")
            .is_none());
        assert!(mgr
            .consume_terminal_transcript_echo(&sid, 9, "different")
            .is_none());
        assert_eq!(
            mgr.consume_terminal_transcript_echo(&sid, 9, "repeat me")
                .unwrap()
                .client_msg_id
                .as_deref(),
            Some("first")
        );
        assert_eq!(
            mgr.consume_terminal_transcript_echo(&sid, 9, "repeat me")
                .unwrap()
                .client_msg_id
                .as_deref(),
            Some("second")
        );
        assert!(mgr
            .consume_terminal_transcript_echo(&sid, 9, "repeat me")
            .is_none());

        mgr.expect_terminal_transcript_echo(sid, 9, "cancelled".to_string(), None);
        assert!(mgr.cancel_terminal_transcript_echo(&sid, 9, "cancelled"));
        assert!(mgr
            .consume_terminal_transcript_echo(&sid, 9, "cancelled")
            .is_none());
    }

    #[test]
    fn pane_status_cache_replays_latest_statuses_and_clears_idle_panes() {
        let mgr = SessionManager::new();
        let sid = Uuid::new_v4();
        mgr.create_session(sid, Uuid::new_v4(), Uuid::new_v4());

        assert!(mgr.get_pane_statuses(&sid).is_empty());

        mgr.set_pane_status(
            &sid,
            PaneType::Deadloop,
            11,
            Some("Thinking...".to_string()),
        );
        mgr.set_pane_status(
            &sid,
            PaneType::Interactive,
            22,
            Some("Waiting for input".to_string()),
        );

        assert_eq!(
            sorted_pane_statuses(&mgr, &sid),
            vec![
                (PaneType::Deadloop, 11, "Thinking...".to_string()),
                (PaneType::Interactive, 22, "Waiting for input".to_string()),
            ]
        );

        mgr.set_pane_status(
            &sid,
            PaneType::Interactive,
            11,
            Some("Running tool".to_string()),
        );

        assert_eq!(
            sorted_pane_statuses(&mgr, &sid),
            vec![
                (PaneType::Interactive, 11, "Running tool".to_string()),
                (PaneType::Interactive, 22, "Waiting for input".to_string()),
            ],
            "latest status and PaneType should replace the previous entry for that pane_id"
        );

        mgr.set_pane_status(&sid, PaneType::Interactive, 11, None);

        let first_idle_since = mgr
            .get_pane_idle_since(&sid)
            .get(&11)
            .cloned()
            .expect("working-to-idle transition records its time");
        mgr.set_pane_status(&sid, PaneType::Interactive, 11, None);
        assert_eq!(
            mgr.get_pane_idle_since(&sid).get(&11),
            Some(&first_idle_since),
            "replaying idle must not make an already-idle pane look newer"
        );

        assert_eq!(
            sorted_pane_statuses(&mgr, &sid),
            vec![(PaneType::Interactive, 22, "Waiting for input".to_string())],
            "None status clears only the matching pane entry"
        );

        mgr.set_pane_status(
            &sid,
            PaneType::Interactive,
            11,
            Some("Working again".to_string()),
        );
        assert!(
            !mgr.get_pane_idle_since(&sid).contains_key(&11),
            "a new working interval clears the previous idle transition"
        );
    }

    #[tokio::test]
    async fn attached_web_peers_receive_cli_presence_transitions() {
        let mgr = SessionManager::new();
        let user_id = Uuid::new_v4();
        let first_cli_id = Uuid::new_v4();
        let replacement_cli_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let web_id = Uuid::new_v4();
        let (first_cli_tx, _first_cli_rx) = mpsc::channel(1);
        let (replacement_cli_tx, _replacement_cli_rx) = mpsc::channel(1);
        let (web_tx, mut web_rx) = mpsc::channel(4);

        mgr.register_cli(first_cli_id, user_id, first_cli_tx, None);
        mgr.create_cli_session(session_id, first_cli_id, None, None);
        mgr.register_web(web_id, web_tx);
        assert!(mgr.attach_web_to_session(&session_id, web_id, Some(first_cli_id),));

        mgr.register_cli(replacement_cli_id, user_id, replacement_cli_tx, None);
        mgr.create_cli_session(session_id, replacement_cli_id, None, None);
        assert!(matches!(
            web_rx.recv().await,
            Some(ServerToWeb::SessionAttached {
                session_id: received_session_id,
                has_active_cli: true,
            }) if received_session_id == session_id
        ));

        mgr.unregister_cli(&replacement_cli_id);
        assert!(matches!(
            web_rx.recv().await,
            Some(ServerToWeb::SessionAttached {
                session_id: received_session_id,
                has_active_cli: false,
            }) if received_session_id == session_id
        ));
    }

    #[test]
    fn broadcast_machines_update_includes_cached_shared_refs_without_duplicates() {
        let mgr = SessionManager::new();
        let viewer_id = Uuid::new_v4();
        let teammate_id = Uuid::new_v4();
        let owned_machine_id = Uuid::new_v4();
        let shared_machine_id = Uuid::new_v4();

        let (owned_tx, _owned_rx) = mpsc::channel(1);
        mgr.register_daemon(
            owned_machine_id,
            viewer_id,
            owned_tx,
            test_machine(owned_machine_id, "ViewerHost"),
            vec![test_project("owned", "/work/owned")],
        );
        let (shared_tx, _shared_rx) = mpsc::channel(1);
        mgr.register_daemon(
            shared_machine_id,
            teammate_id,
            shared_tx,
            test_machine(shared_machine_id, "SharedHost"),
            vec![
                test_project("shared-match", "/team/shared"),
                test_project("shared-other", "/team/other"),
            ],
        );

        mgr.set_shared_project_refs_for_user(
            viewer_id,
            HashSet::from([
                ("sharedhost".to_string(), "/team/shared".to_string()),
                ("viewerhost".to_string(), "/work/owned".to_string()),
            ]),
            HashSet::new(),
        );

        let web_connection_id = Uuid::new_v4();
        let (web_tx, mut web_rx) = mpsc::channel(1);
        mgr.register_web(web_connection_id, web_tx);
        mgr.set_web_user(web_connection_id, viewer_id);

        mgr.broadcast_machines_update_for_user(&viewer_id);

        let ServerToWeb::Machines { machines } = web_rx.try_recv().expect("machine broadcast")
        else {
            panic!("expected machines broadcast");
        };
        assert_eq!(
            machines
                .iter()
                .filter(|machine| machine.machine.machine_id == owned_machine_id)
                .count(),
            1,
            "owned machine should not be duplicated when it also matches shared refs"
        );
        let shared = machines
            .iter()
            .find(|machine| machine.machine.machine_id == shared_machine_id)
            .expect("broadcast should include cached shared machine");
        assert_eq!(shared.projects.len(), 1);
        assert_eq!(shared.projects[0].project_id, "shared-match");
    }

    #[tokio::test]
    async fn route_to_web_skips_full_sender_and_delivers_to_available_clients() {
        let mgr = SessionManager::new();
        let session_id = Uuid::new_v4();
        let user_id = Uuid::new_v4();
        let full_web_id = Uuid::new_v4();
        let available_web_id = Uuid::new_v4();

        let (full_tx, mut full_rx) = mpsc::channel(1);
        full_tx
            .try_send(ServerToWeb::SessionStatus {
                status: shared::SessionStatus::Pending,
            })
            .expect("pre-fill stale client queue");
        mgr.register_web(full_web_id, full_tx);
        mgr.create_session(session_id, user_id, full_web_id);

        let (available_tx, mut available_rx) = mpsc::channel(1);
        mgr.register_web(available_web_id, available_tx);
        assert!(mgr.attach_web_to_session(&session_id, available_web_id, None));

        let sent = mgr
            .route_to_web(
                &session_id,
                ServerToWeb::SessionStatus {
                    status: shared::SessionStatus::Connected,
                },
            )
            .await;

        assert!(sent, "available client should receive the broadcast");
        match available_rx
            .try_recv()
            .expect("available client receives broadcast")
        {
            ServerToWeb::SessionStatus { status } => {
                assert_eq!(status, shared::SessionStatus::Connected);
            }
            other => panic!("expected session status broadcast, got {other:?}"),
        }
        match full_rx
            .try_recv()
            .expect("full client keeps original queued message")
        {
            ServerToWeb::SessionStatus { status } => {
                assert_eq!(status, shared::SessionStatus::Pending);
            }
            other => panic!("expected original session status message, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn narrowed_machine_policy_detaches_only_the_affected_cluster_member() {
        let mgr = SessionManager::new();
        let cluster_owner = Uuid::new_v4();
        let member = Uuid::new_v4();
        let cli_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let blocked_machine = Uuid::new_v4();
        let allowed_machine = Uuid::new_v4();
        let web_id = Uuid::new_v4();
        let (cli_tx, _cli_rx) = mpsc::channel(2);
        mgr.register_cli(cli_id, cluster_owner, cli_tx, None);
        assert!(matches!(
            mgr.attach_cli_instance(session_id, cli_id, Some(blocked_machine), None, None),
            AttachOutcome::Attached { primary: true, .. }
        ));
        let (web_tx, mut web_rx) = mpsc::channel(2);
        mgr.register_web(web_id, web_tx);
        mgr.set_web_user(web_id, member);
        assert!(mgr.attach_web_to_session(&session_id, web_id, Some(cli_id)));

        let allowed_machine_ids = HashSet::from([allowed_machine]);
        assert_eq!(
            mgr.enforce_cluster_machine_access_for_user(
                cluster_owner,
                member,
                Some(&allowed_machine_ids),
            )
            .await,
            1
        );
        assert!(!mgr.is_web_attached_to_session(&session_id, &web_id));
        assert!(matches!(
            web_rx.try_recv(),
            Ok(ServerToWeb::Error { message }) if message.contains("Machine access was removed")
        ));
    }

    #[tokio::test]
    async fn stopping_project_runtime_disconnects_cli_and_detaches_web_viewers() {
        let mgr = SessionManager::new();
        let session_id = Uuid::new_v4();
        let cli_id = Uuid::new_v4();
        let user_id = Uuid::new_v4();
        let web_id = Uuid::new_v4();
        let (cli_tx, mut cli_rx) = mpsc::channel(4);
        mgr.register_cli(cli_id, user_id, cli_tx, None);
        mgr.create_cli_session(session_id, cli_id, None, None);
        mgr.set_session_project(session_id, "project-a".to_string());
        let (web_tx, mut web_rx) = mpsc::channel(4);
        mgr.register_web(web_id, web_tx);
        assert!(mgr.attach_web_to_session(&session_id, web_id, Some(cli_id)));

        assert_eq!(mgr.stop_project_runtime("project-a").await, 1);
        assert!(!mgr.is_cli_connected(&cli_id));
        assert!(matches!(
            cli_rx.try_recv(),
            Ok(ServerToCli::SessionRejected { session_id: got, .. }) if got == session_id
        ));
        assert!(matches!(web_rx.try_recv(), Ok(ServerToWeb::Error { .. })));
        assert!(
            !mgr.route_to_web(
                &session_id,
                ServerToWeb::SessionStatus {
                    status: shared::SessionStatus::Connected,
                },
            )
            .await
        );
    }

    #[tokio::test]
    async fn project_access_revocation_is_targeted_and_project_purge_clears_all_state() {
        let mgr = SessionManager::new();
        let owner_user = Uuid::new_v4();
        let member_user = Uuid::new_v4();
        let owner_cli = Uuid::new_v4();
        let member_cli = Uuid::new_v4();
        let owner_session = Uuid::new_v4();
        let member_session = Uuid::new_v4();
        let owner_web = Uuid::new_v4();
        let member_web = Uuid::new_v4();

        let (owner_cli_tx, _owner_cli_rx) = mpsc::channel(8);
        let (member_cli_tx, mut member_cli_rx) = mpsc::channel(8);
        mgr.register_cli(owner_cli, owner_user, owner_cli_tx, None);
        mgr.register_cli(member_cli, member_user, member_cli_tx, None);
        mgr.create_cli_session(owner_session, owner_cli, None, None);
        mgr.create_cli_session(member_session, member_cli, None, None);
        mgr.set_session_project(owner_session, "project-a".to_string());
        mgr.set_session_project(member_session, "project-a".to_string());

        let (owner_web_tx, mut owner_web_rx) = mpsc::channel(8);
        let (member_web_tx, mut member_web_rx) = mpsc::channel(8);
        mgr.register_web(owner_web, owner_web_tx);
        mgr.set_web_user(owner_web, owner_user);
        mgr.register_web(member_web, member_web_tx);
        mgr.set_web_user(member_web, member_user);
        assert!(mgr.attach_web_to_session(&owner_session, owner_web, Some(owner_cli)));
        assert!(mgr.attach_web_to_session(&owner_session, member_web, None));
        assert!(mgr.attach_web_to_session(&member_session, member_web, Some(member_cli)));

        mgr.notify_project_access_changed(
            &owner_user,
            "project-a",
            ProjectAccessChange::Transferred,
            Some("user"),
        );
        assert!(matches!(
            owner_web_rx.try_recv(),
            Ok(ServerToWeb::ProjectAccessChanged {
                change: ProjectAccessChange::Transferred,
                role: Some(role),
                ..
            }) if role == "user"
        ));
        assert!(
            mgr.is_cli_connected(&owner_cli),
            "transfer does not stop runtime"
        );
        while member_web_rx.try_recv().is_ok() {}

        let revoked = mgr
            .revoke_project_access_for_user("project-a", &member_user)
            .await;
        assert!(revoked >= 2);
        assert!(mgr.is_cli_connected(&owner_cli));
        assert!(!mgr.is_cli_connected(&member_cli));
        assert!(matches!(
            member_cli_rx.try_recv(),
            Ok(ServerToCli::SessionRejected { session_id, .. }) if session_id == member_session
        ));
        assert!((0..8).any(|_| matches!(
            member_web_rx.try_recv(),
            Ok(ServerToWeb::ProjectAccessChanged {
                change: ProjectAccessChange::Revoked,
                ..
            })
        )));
        assert!(mgr
            .sessions
            .get(&owner_session)
            .is_some_and(|session| !session.web_connection_ids.contains(&member_web)
                && session.web_connection_ids.contains(&owner_web)));

        mgr.append_terminal_output(&owner_session, 9, None, b"secret", 1);
        mgr.record_input_id(owner_session, "input".to_string(), "time".to_string());
        mgr.expect_terminal_transcript_echo(owner_session, 9, "secret prompt".to_string(), None);
        mgr.purge_project_state("project-a", &[owner_user, member_user])
            .await;
        assert!(!mgr.is_cli_connected(&owner_cli));
        assert!(mgr.project_for_session(&owner_session).is_none());
        assert!(mgr.project_for_session(&member_session).is_none());
        assert!(!mgr.sessions.contains_key(&owner_session));
        assert!(!mgr.sessions.contains_key(&member_session));
        assert!(mgr.terminal_snapshot(&owner_session, 9).is_none());
        assert!(mgr.seen_input_id(&owner_session, "input").is_none());
        assert!(mgr
            .consume_terminal_transcript_echo(&owner_session, 9, "secret prompt")
            .is_none());
    }

    #[test]
    fn project_policy_capabilities_are_explicit_and_peer_scoped() {
        let mgr = SessionManager::new();
        let cli_id = Uuid::new_v4();
        let user_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let web_id = Uuid::new_v4();
        let other_web_id = Uuid::new_v4();
        let (cli_tx, _cli_rx) = mpsc::channel(1);
        let (web_tx, _web_rx) = mpsc::channel(1);
        let (other_web_tx, _other_web_rx) = mpsc::channel(1);
        mgr.register_cli(cli_id, user_id, cli_tx, None);
        mgr.create_cli_session(session_id, cli_id, None, None);
        mgr.register_web(web_id, web_tx);
        mgr.register_web(other_web_id, other_web_tx);
        assert!(!mgr.session_supports_capability(&session_id, shared::PROJECT_POLICY_CAPABILITY,));
        mgr.set_cli_capabilities(cli_id, vec![shared::PROJECT_POLICY_CAPABILITY.to_string()]);
        assert!(mgr.session_supports_capability(&session_id, shared::PROJECT_POLICY_CAPABILITY,));
        assert!(!mgr.web_supports_capability(&web_id, shared::PANE_WORK_SUMMARY_CAPABILITY));
        mgr.set_web_capabilities(
            web_id,
            vec![shared::PANE_WORK_SUMMARY_CAPABILITY.to_string()],
        );
        assert!(mgr.web_supports_capability(&web_id, shared::PANE_WORK_SUMMARY_CAPABILITY));
        assert!(!mgr.web_supports_capability(&other_web_id, shared::PANE_WORK_SUMMARY_CAPABILITY));
    }

    #[tokio::test]
    async fn effective_policy_broadcast_reaches_cli_and_web() {
        let mgr = SessionManager::new();
        let session_id = Uuid::new_v4();
        let cli_id = Uuid::new_v4();
        let user_id = Uuid::new_v4();
        let web_id = Uuid::new_v4();
        let (cli_tx, mut cli_rx) = mpsc::channel(2);
        let (web_tx, mut web_rx) = mpsc::channel(2);

        mgr.register_cli(cli_id, user_id, cli_tx, None);
        mgr.create_cli_session(session_id, cli_id, None, None);
        mgr.set_session_project(session_id, "project-a".to_string());
        mgr.register_web(web_id, web_tx);
        assert!(mgr.attach_web_to_session(&session_id, web_id, Some(cli_id)));

        let policy = shared::EffectiveProjectPolicy {
            team_available: false,
            allowed_launch_profiles: vec!["terminal:codex:official:default".to_string()],
            version: 42,
            project_suspended: false,
        };
        mgr.broadcast_project_policy("project-a", policy.clone())
            .await;

        assert!(matches!(
            cli_rx.try_recv(),
            Ok(ServerToCli::ProjectPolicy {
                session_id: got_session,
                policy: got_policy,
            }) if got_session == session_id && got_policy == policy
        ));
        assert!(matches!(
            web_rx.try_recv(),
            Ok(ServerToWeb::ProjectPolicyChanged {
                session_id: got_session,
                policy: got_policy,
                noncompliant_pane_ids,
            }) if got_session == session_id
                && got_policy == policy
                && noncompliant_pane_ids.is_empty()
        ));
    }

    /// `team_available` and a pane's `managed` marker survive only so older
    /// clients and older `.apas` files keep parsing. A stored managed pane
    /// whose launch profile is allowed used to be reported as outside policy
    /// whenever the field was false, which is its default.
    #[tokio::test]
    async fn the_retained_team_field_marks_no_pane_noncompliant() {
        for team_available in [false, true] {
            let mgr = SessionManager::new();
            let session_id = Uuid::new_v4();
            let cli_id = Uuid::new_v4();
            let web_id = Uuid::new_v4();
            let (cli_tx, _cli_rx) = mpsc::channel(2);
            let (web_tx, mut web_rx) = mpsc::channel(2);
            mgr.register_cli(cli_id, Uuid::new_v4(), cli_tx, None);
            mgr.create_cli_session(session_id, cli_id, None, None);
            mgr.set_session_project(session_id, "project-a".to_string());
            mgr.register_web(web_id, web_tx);
            assert!(mgr.attach_web_to_session(&session_id, web_id, Some(cli_id)));

            let mut managed = test_pane_config(7);
            managed.kind = shared::PaneKind::Terminal;
            managed.provider = shared::Provider::Codex;
            managed.managed = true;
            let mut outside = test_pane_config(8);
            outside.kind = shared::PaneKind::Terminal;
            outside.provider = shared::Provider::Claude;
            mgr.set_session_panes(&session_id, vec![managed, outside]);

            mgr.broadcast_project_policy(
                "project-a",
                shared::EffectiveProjectPolicy {
                    team_available,
                    allowed_launch_profiles: vec!["terminal:codex:official:default".to_string()],
                    version: 42,
                    project_suspended: false,
                },
            )
            .await;

            assert!(
                matches!(
                    web_rx.try_recv(),
                    Ok(ServerToWeb::ProjectPolicyChanged {
                        noncompliant_pane_ids,
                        ..
                    }) if noncompliant_pane_ids == vec![8]
                ),
                "team_available = {team_available}: only the launch profile decides"
            );
        }
    }

    #[test]
    fn terminal_scrollback_accumulates_and_reports_latest_seq() {
        let sessions = SessionManager::new();
        let sid = Uuid::new_v4();
        let instance = Uuid::new_v4();

        assert!(sessions.terminal_snapshot(&sid, 7).is_none());

        assert!(sessions.append_terminal_output(&sid, 7, Some(instance), b"hello ", 0));
        assert!(sessions.append_terminal_output(&sid, 7, Some(instance), b"world", 1));

        let snapshot = sessions.terminal_snapshot(&sid, 7).expect("snapshot");
        assert_eq!(snapshot.bytes, b"hello world");
        assert_eq!(snapshot.seq, 1);
        assert!(!snapshot.truncated);
        assert_eq!(snapshot.instance_id, Some(instance));
        assert_eq!(snapshot.lifecycle, TerminalLifecycle::Unknown);
    }

    #[test]
    fn terminal_scrollback_evicts_oldest_and_flags_truncation() {
        let sessions = SessionManager::new();
        let sid = Uuid::new_v4();

        // Overflow the cap, then verify we kept the *newest* bytes: a
        // terminal's useful state is its latest frame, so dropping from
        // the front is the only correct eviction direction.
        let filler = vec![b'a'; TERMINAL_SCROLLBACK_MAX_BYTES];
        sessions.append_terminal_output(&sid, 1, None, &filler, 0);
        sessions.append_terminal_output(&sid, 1, None, b"TAIL", 1);

        let snapshot = sessions.terminal_snapshot(&sid, 1).expect("snapshot");
        assert_eq!(snapshot.bytes.len(), TERMINAL_SCROLLBACK_MAX_BYTES);
        assert!(snapshot.bytes.ends_with(b"TAIL"));
        assert_eq!(snapshot.seq, 1);
        assert!(
            snapshot.truncated,
            "client must be told the replay may start mid-escape-sequence"
        );
    }

    #[test]
    fn terminal_scrollback_is_isolated_per_pane_and_session() {
        let sessions = SessionManager::new();
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();

        sessions.append_terminal_output(&a, 1, None, b"pane-a1", 0);
        sessions.append_terminal_output(&a, 2, None, b"pane-a2", 0);
        sessions.append_terminal_output(&b, 1, None, b"pane-b1", 0);

        assert_eq!(sessions.terminal_snapshot(&a, 1).unwrap().bytes, b"pane-a1");
        assert_eq!(sessions.terminal_snapshot(&a, 2).unwrap().bytes, b"pane-a2");
        assert_eq!(sessions.terminal_snapshot(&b, 1).unwrap().bytes, b"pane-b1");

        // Removing one pane must not disturb the other panes or sessions —
        // a pane_id is only unique within a session.
        sessions.clear_terminal_scrollback(&a, 1);
        assert!(sessions.terminal_snapshot(&a, 1).is_none());
        assert_eq!(sessions.terminal_snapshot(&a, 2).unwrap().bytes, b"pane-a2");
        assert_eq!(sessions.terminal_snapshot(&b, 1).unwrap().bytes, b"pane-b1");
    }

    #[test]
    fn cli_disconnect_retains_bytes_and_preserves_exited_state() {
        let sessions = SessionManager::new();
        let dead = Uuid::new_v4();
        let alive = Uuid::new_v4();
        let running_instance = Uuid::new_v4();
        let exited_instance = Uuid::new_v4();

        sessions.reconcile_terminal_state(
            &dead,
            1,
            Some(running_instance),
            TerminalLifecycle::Running,
            None,
            None,
        );
        sessions.append_terminal_output(&dead, 1, Some(running_instance), b"x", 0);
        sessions.reconcile_terminal_state(
            &dead,
            2,
            Some(exited_instance),
            TerminalLifecycle::Exited,
            Some("status 7".into()),
            None,
        );
        sessions.append_terminal_output(&dead, 2, Some(exited_instance), b"y", 0);
        sessions.append_terminal_output(&alive, 1, None, b"z", 0);

        let changed = sessions.mark_terminals_disconnected(&dead, |_, _| true);
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].0, 1);

        let running = sessions.terminal_snapshot(&dead, 1).unwrap();
        assert_eq!(running.bytes, b"x");
        assert_eq!(running.lifecycle, TerminalLifecycle::Disconnected);
        let exited = sessions.terminal_snapshot(&dead, 2).unwrap();
        assert_eq!(exited.bytes, b"y");
        assert_eq!(exited.lifecycle, TerminalLifecycle::Exited);
        assert_eq!(exited.status.as_deref(), Some("status 7"));
        assert_eq!(sessions.terminal_snapshot(&alive, 1).unwrap().bytes, b"z");
    }

    #[test]
    fn same_instance_reconnect_preserves_presentation() {
        let sessions = SessionManager::new();
        let sid = Uuid::new_v4();
        let instance = Uuid::new_v4();
        sessions.reconcile_terminal_state(
            &sid,
            2,
            Some(instance),
            TerminalLifecycle::Running,
            None,
            None,
        );
        sessions.append_terminal_output(&sid, 2, Some(instance), b"before", 0);
        sessions.mark_terminals_disconnected(&sid, |_, _| true);

        let reconciled = sessions
            .reconcile_terminal_state(
                &sid,
                2,
                Some(instance),
                TerminalLifecycle::Running,
                None,
                None,
            )
            .expect("same instance accepted");
        assert_eq!(reconciled.bytes, b"before");
        assert_eq!(reconciled.lifecycle, TerminalLifecycle::Running);
        assert!(sessions.append_terminal_output(&sid, 2, Some(instance), b" after", 1));
        assert_eq!(
            sessions.terminal_snapshot(&sid, 2).unwrap().bytes,
            b"before after"
        );
    }

    #[test]
    fn replacement_instance_resets_and_stale_events_are_ignored() {
        let sessions = SessionManager::new();
        let sid = Uuid::new_v4();
        let old = Uuid::new_v4();
        let new = Uuid::new_v4();
        sessions.reconcile_terminal_state(
            &sid,
            3,
            Some(old),
            TerminalLifecycle::Running,
            None,
            None,
        );
        sessions.append_terminal_output(&sid, 3, Some(old), b"old", 4);

        let replacement = sessions
            .reconcile_terminal_state(&sid, 3, Some(new), TerminalLifecycle::Running, None, None)
            .expect("new running instance replaces old state");
        assert!(replacement.bytes.is_empty());
        assert_eq!(replacement.seq, 0);
        assert_eq!(replacement.instance_id, Some(new));

        assert!(sessions.append_terminal_output(&sid, 3, Some(new), b"new", 0));
        assert!(!sessions.append_terminal_output(&sid, 3, Some(old), b" stale", 5));
        assert!(sessions
            .record_terminal_exit(&sid, 3, Some(old), Some("old exit".into()))
            .is_none());
        assert!(sessions
            .reconcile_terminal_state(
                &sid,
                3,
                Some(old),
                TerminalLifecycle::Exited,
                Some("old state".into()),
                None,
            )
            .is_none());
        let current = sessions.terminal_snapshot(&sid, 3).unwrap();
        assert_eq!(current.bytes, b"new");
        assert_eq!(current.lifecycle, TerminalLifecycle::Running);
        assert_eq!(current.instance_id, Some(new));
    }

    #[test]
    fn exit_without_output_is_retained_for_later_attach() {
        let sessions = SessionManager::new();
        let sid = Uuid::new_v4();
        let instance = Uuid::new_v4();
        let snapshot = sessions
            .record_terminal_exit(&sid, 9, Some(instance), Some("status 1".into()))
            .expect("exit accepted");
        assert!(snapshot.bytes.is_empty());
        assert_eq!(snapshot.lifecycle, TerminalLifecycle::Exited);
        assert_eq!(snapshot.status.as_deref(), Some("status 1"));
        assert_eq!(sessions.mark_terminals_disconnected(&sid, |_, _| true).len(), 0);
        assert_eq!(
            sessions.terminal_snapshot(&sid, 9).unwrap().lifecycle,
            TerminalLifecycle::Exited
        );
    }

    #[test]
    fn legacy_output_is_accepted_but_does_not_confirm_running() {
        let sessions = SessionManager::new();
        let sid = Uuid::new_v4();
        assert!(sessions.append_terminal_output(&sid, 4, None, b"legacy", 0));
        let snapshot = sessions.terminal_snapshot(&sid, 4).unwrap();
        assert_eq!(snapshot.bytes, b"legacy");
        assert_eq!(snapshot.instance_id, None);
        assert_eq!(snapshot.lifecycle, TerminalLifecycle::Unknown);
    }

    #[test]
    fn pending_decisions_accept_only_the_first_exact_response() {
        let sessions = SessionManager::new();
        let session_id = Uuid::new_v4();
        sessions.register_pending_decision(
            session_id,
            "tool-1".to_string(),
            Some(7),
            shared::MutationKind::Question,
        );
        assert!(sessions
            .claim_pending_decision(
                session_id,
                "tool-1",
                Some(8),
                shared::MutationKind::Question,
            )
            .is_none());
        assert!(sessions
            .claim_pending_decision(
                session_id,
                "tool-1",
                Some(7),
                shared::MutationKind::PlanReview,
            )
            .is_none());
        let claimed = sessions
            .claim_pending_decision(
                session_id,
                "tool-1",
                Some(7),
                shared::MutationKind::Question,
            )
            .expect("first exact response claims the decision");
        assert_eq!(claimed.pane_id, Some(7));
        assert!(sessions
            .claim_pending_decision(
                session_id,
                "tool-1",
                Some(7),
                shared::MutationKind::Question,
            )
            .is_none());
    }

    #[test]
    fn mutation_request_retry_replays_original_ack_without_reclaiming() {
        let sessions = SessionManager::new();
        let user_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        assert!(matches!(
            sessions.claim_mutation_request(user_id, "request-1"),
            MutationRequestClaim::New
        ));
        assert!(matches!(
            sessions.claim_mutation_request(user_id, "request-1"),
            MutationRequestClaim::InFlight
        ));

        sessions.complete_mutation_request(
            user_id,
            "request-1".to_string(),
            ServerToWeb::MutationAck {
                request_id: "request-1".to_string(),
                session_id,
                pane_id: Some(4),
                mutation: shared::MutationKind::Interrupt,
                accepted: true,
                error: None,
                question_pending: None,
            },
        );

        let MutationRequestClaim::Replay(ServerToWeb::MutationAck {
            request_id,
            session_id: replayed_session,
            accepted,
            ..
        }) = sessions.claim_mutation_request(user_id, "request-1")
        else {
            panic!("completed request should replay its acknowledgement");
        };
        assert_eq!(request_id, "request-1");
        assert_eq!(replayed_session, session_id);
        assert!(accepted);
    }

    #[test]
    fn mutation_request_acknowledgements_are_scoped_and_bounded_per_user() {
        let sessions = SessionManager::new();
        let first_user = Uuid::new_v4();
        let second_user = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        for index in 0..129 {
            let request_id = format!("request-{index}");
            assert!(matches!(
                sessions.claim_mutation_request(first_user, &request_id),
                MutationRequestClaim::New
            ));
            sessions.complete_mutation_request(
                first_user,
                request_id.clone(),
                ServerToWeb::MutationAck {
                    request_id,
                    session_id,
                    pane_id: None,
                    mutation: shared::MutationKind::Question,
                    accepted: false,
                    error: Some("stale".to_string()),
                    question_pending: None,
                },
            );
        }
        assert!(matches!(
            sessions.claim_mutation_request(first_user, "request-0"),
            MutationRequestClaim::New
        ));
        assert!(matches!(
            sessions.claim_mutation_request(second_user, "request-128"),
            MutationRequestClaim::New
        ));
    }

    #[test]
    fn lifecycle_requests_deduplicate_scope_and_replay_terminal_outcomes() {
        let sessions = SessionManager::new();
        let request_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let user_id = Uuid::new_v4();
        let operation = shared::CliLifecycleOperation::RebootCli;
        assert!(matches!(
            sessions.claim_lifecycle_request(request_id, session_id, user_id, operation),
            LifecycleRequestClaim::New
        ));
        assert!(matches!(
            sessions.claim_lifecycle_request(request_id, session_id, user_id, operation),
            LifecycleRequestClaim::InFlight(_)
        ));
        assert!(matches!(
            sessions.claim_lifecycle_request(request_id, Uuid::new_v4(), user_id, operation),
            LifecycleRequestClaim::Conflict
        ));

        sessions
            .update_lifecycle_request(
                request_id,
                session_id,
                operation,
                shared::CliLifecyclePhase::Succeeded,
                Some("reconciled".to_string()),
                None,
            )
            .expect("known lifecycle request");
        let LifecycleRequestClaim::Replay(replayed) =
            sessions.claim_lifecycle_request(request_id, session_id, user_id, operation)
        else {
            panic!("terminal result must replay");
        };
        assert_eq!(replayed.phase, shared::CliLifecyclePhase::Succeeded);
        assert!(sessions
            .update_lifecycle_request(
                request_id,
                session_id,
                operation,
                shared::CliLifecyclePhase::Reconnecting,
                None,
                None,
            )
            .is_none());
    }

    #[test]
    fn lifecycle_timeout_and_access_revocation_are_authoritative() {
        let sessions = SessionManager::new();
        let request_id = Uuid::new_v4();
        let session_id = Uuid::new_v4();
        let user_id = Uuid::new_v4();
        let operation = shared::CliLifecycleOperation::RebootCli;
        assert!(matches!(
            sessions.claim_lifecycle_request(request_id, session_id, user_id, operation),
            LifecycleRequestClaim::New
        ));
        let timed_out = sessions
            .timeout_lifecycle_request(request_id)
            .expect("pending request times out");
        assert_eq!(timed_out.phase, shared::CliLifecyclePhase::TimedOut);
        sessions.clear_lifecycle_for_session_user(session_id, user_id);
        assert!(matches!(
            sessions.claim_lifecycle_request(request_id, session_id, user_id, operation),
            LifecycleRequestClaim::New
        ));
    }

    #[tokio::test]
    async fn project_cleanup_waits_for_zero_remaining_pane_hosts() {
        let sessions = std::sync::Arc::new(SessionManager::new());
        let machine_id = Uuid::new_v4();
        let user_id = Uuid::new_v4();
        let (daemon_tx, mut daemon_rx) = mpsc::channel(4);
        sessions.register_daemon(
            machine_id,
            user_id,
            daemon_tx,
            test_machine(machine_id, "host-a"),
            vec![test_project("project-a", "/work/project-a")],
        );
        sessions.set_daemon_capabilities(
            machine_id,
            vec![shared::PANE_HOST_CLEANUP_ACK_CAPABILITY.to_string()],
        );

        let waiting_sessions = sessions.clone();
        let waiting = tokio::spawn(async move {
            waiting_sessions
                .confirm_project_runtime_stopped("project-a")
                .await
        });
        let ServerToDaemon::StopProjectCli {
            project_id,
            request_id: Some(request_id),
        } = daemon_rx.recv().await.expect("cleanup command")
        else {
            panic!("expected correlated project cleanup command");
        };
        sessions.complete_project_runtime_stop(request_id, project_id, true, 0, None);

        assert_eq!(waiting.await.unwrap().unwrap(), 1);
    }
}
