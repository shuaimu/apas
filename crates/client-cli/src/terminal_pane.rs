//! Pty-hosted terminal panes (`shared::PaneKind::Terminal`).
//!
//! The legacy/managed-team pane kind runs a provider headlessly
//! (`claude --print --output-format stream-json`) and parses structured
//! events. The normal user-created terminal pane instead allocates a pty, execs
//! the provider's **real interactive TUI**, and ships the raw bytes to the
//! browser where xterm.js renders them. Nothing is parsed, so nothing
//! needs to be kept in sync with a provider's output
//! format — the point of the feature is to reuse the CLI as it ships.
//!
//! The only flags passed are the provider's resume arguments (on restore),
//! its permission-bypass flag, and its provider-specific initial-prompt form:
//! a pane driven from a browser has nobody at the keyboard to answer an
//! approval prompt, and agent panes already launch with the same bypass. See
//! [`permission_bypass_flag_for`].
//!
//! Provider output still has none of the headless path's structured events.
//! APAS reconstructs conversation, usage, and coarse working/idle state from
//! provider transcripts, while git supplies diffs independently. Fine-grained
//! tool status and plan review remain unavailable. See the `PaneKind` docs in
//! `shared`.
//!
//! Lifetime: the pty is a child of the CLI process, so a terminal pane
//! dies when `apas` restarts. [`TerminalHandle::spawn`] therefore re-execs the
//! provider and asks it to resume the pane's conversation. Claude can resume
//! the exact pinned session id; Codex resumes the exact id APAS learned from
//! its process-owned rollout (or shows its picker for an older unknown pane),
//! while OpenCode exposes its own cwd-scoped resume mechanism.

use anyhow::{Context, Result};
use base64::Engine as _;
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};
use shared::{CliToServer, Provider, TerminalLifecycle};
use std::collections::HashMap;
use std::io::{Read, Write};
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use tokio::sync::mpsc as tokio_mpsc;
use uuid::Uuid;

pub(crate) mod provider_group;
use provider_group::{Process, ProviderGroup};

/// Registry of live terminal panes, keyed by `pane_id`.
///
/// Separate from the agent panes' `InputChannels` on purpose: agent input
/// is a prompt string routed into a turn loop, terminal input is raw
/// keystrokes written straight to a pty. Keeping them apart means the
/// `Terminal*` messages never touch the agent path.
pub type TerminalPanes = Arc<Mutex<HashMap<u32, TerminalRuntimeHandle>>>;

/// What counts a tab in on its Codex instance. Dropping it counts the tab out.
pub(crate) type CodexLease = Box<dyn Send + Sync>;

/// The Codex instance a terminal runs on, shared by the clones of its handle.
/// A terminal without one is on the machine's Default login.
#[derive(Clone)]
pub struct CodexInstanceTab {
    id: String,
    /// Which sign-in to the instance the tab was let onto.
    sign_in: String,
    /// Taken when the terminal ends, and dropped once its Codex is gone.
    lease: Arc<Mutex<Option<Arc<CodexLease>>>>,
}

impl CodexInstanceTab {
    pub(crate) fn new(id: &str, sign_in: &str, lease: CodexLease) -> Self {
        Self {
            id: id.to_string(),
            sign_in: sign_in.to_string(),
            lease: Arc::new(Mutex::new(Some(Arc::new(lease)))),
        }
    }

    /// The same for one attempt at a terminal. A launch can go through several,
    /// as when an adopted process turns out to have exited, and the end of one
    /// must not count out the next.
    fn for_terminal(&self) -> Self {
        let lease = self.lease.lock().ok().and_then(|lease| lease.clone());
        Self {
            id: self.id.clone(),
            sign_in: self.sign_in.clone(),
            lease: Arc::new(Mutex::new(lease)),
        }
    }

    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    pub(crate) fn login(&self) -> crate::pane_host::CodexLogin<'_> {
        crate::pane_host::CodexLogin {
            instance: &self.id,
            sign_in: &self.sign_in,
        }
    }

    /// Take the lease of a terminal that is ending, with the processes it
    /// stands for. Call it before anything is killed: afterwards an app-server
    /// can no longer be told by its parent. `None` when it was taken already.
    fn leave(&self, group: Option<&ProviderGroup>) -> Option<DepartingCodex> {
        let lease = self.lease.lock().ok()?.take()?;
        Some(DepartingCodex {
            lease,
            processes: group.cloned().map(CodexProcesses::of),
        })
    }
}

/// How long the Codex of a closed terminal gets to exit by itself, and then
/// after SIGTERM. Together well inside the 15 seconds a sign-out waits.
const CODEX_EXIT_GRACE: std::time::Duration = std::time::Duration::from_secs(2);
/// How long a terminal that ended by itself stays counted in while something
/// of its process group remains.
const CODEX_LEFTOVER_WAIT: std::time::Duration = std::time::Duration::from_secs(10);
const CODEX_EXIT_POLL: std::time::Duration = std::time::Duration::from_millis(100);

/// The lease of a terminal that is ending, and what has to be gone first.
///
/// Killing a terminal returns before its Codex has exited: a pane host's
/// provider only hears of it through its closed pty. A Codex that still runs
/// can write a refreshed login back after a sign-out removed it.
struct DepartingCodex {
    lease: Arc<CodexLease>,
    processes: Option<CodexProcesses>,
}

impl DepartingCodex {
    /// The terminal was ended here: give the lease back when its Codex is
    /// gone, and make sure that it goes.
    fn ended(self) {
        self.wait_on_a_thread(true);
    }

    /// The terminal's own process exited. What it may have left in its group
    /// is not killed, and not waited for without a limit.
    fn exited(self) {
        self.wait_on_a_thread(false);
    }

    fn wait_on_a_thread(self, end: bool) {
        let Some(mut processes) = self.processes else {
            return;
        };
        if processes.left() == Left::Nothing {
            return;
        }
        let lease = self.lease;
        // Without a thread the lease is dropped here, with the closure.
        let _ = thread::Builder::new()
            .name("codex-tab-ending".to_string())
            .spawn(move || {
                let started = std::time::Instant::now();
                let mut signals = [
                    (CODEX_EXIT_GRACE, libc::SIGTERM),
                    (CODEX_EXIT_GRACE * 2, libc::SIGKILL),
                ]
                .into_iter()
                .peekable();
                loop {
                    let waited = started.elapsed();
                    match processes.left() {
                        Left::Nothing => break,
                        Left::Ours if end => {
                            if let Some((_, signal)) =
                                signals.next_if(|(after, _)| waited >= *after)
                            {
                                processes.signal(signal);
                            }
                        }
                        Left::Ours | Left::Unproven => {
                            if waited >= CODEX_LEFTOVER_WAIT {
                                break;
                            }
                        }
                    }
                    thread::sleep(CODEX_EXIT_POLL);
                }
                drop(lease);
            });
    }
}

/// What remains of a terminal's Codex.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Left {
    Nothing,
    /// Something has its group's number, and nothing proves whose it is. It is
    /// never signalled, and never waited for without a limit.
    Unproven,
    Ours,
}

/// One terminal's Codex: its process group and, on Linux, the app-servers the
/// group launched, which lead groups of their own.
struct CodexProcesses {
    group: ProviderGroup,
    servers: Vec<Process>,
}

impl CodexProcesses {
    fn of(mut group: ProviderGroup) -> Self {
        let servers = Self::servers_of(group.number());
        // Asked after they were listed: under a number that is not this
        // terminal's any more they are another tab's.
        let ours = group.is_ours();
        Self {
            group,
            servers: if ours { servers } else { Vec::new() },
        }
    }

    #[cfg(target_os = "linux")]
    fn servers_of(group: i32) -> Vec<Process> {
        crate::transcript::codex_processes(group, std::path::Path::new("/proc"))
            .unwrap_or_default()
            .into_iter()
            .filter_map(|pid| i32::try_from(pid).ok())
            // SAFETY: getpgid only reads the process table.
            .filter(|pid| unsafe { libc::getpgid(*pid) } != group)
            .filter_map(Process::of)
            .collect()
    }

    #[cfg(not(target_os = "linux"))]
    fn servers_of(_group: i32) -> Vec<Process> {
        Vec::new()
    }

    fn left(&mut self) -> Left {
        let ours = self.group.is_ours();
        if (ours && self.group.running()) || self.servers.iter().any(|server| server.running()) {
            Left::Ours
        } else if !ours && self.group.number_in_use() {
            Left::Unproven
        } else {
            Left::Nothing
        }
    }

    fn signal(&mut self, signal: libc::c_int) {
        self.group.signal(signal);
        for server in &self.servers {
            server.signal(signal);
        }
    }
}

/// One server-facing terminal runtime. Persistent hosting is attempted for
/// supported Unix project CLIs; the established in-process PTY remains the
/// safe fallback when prerequisites are unavailable.
#[derive(Clone)]
pub enum TerminalRuntimeHandle {
    Direct(TerminalHandle),
    #[cfg(unix)]
    Hosted(HostedTerminalHandle),
}

impl TerminalRuntimeHandle {
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        pane_id: u32,
        session_id: Uuid,
        conversation_id: Uuid,
        provider: &Provider,
        binary_path: &str,
        cwd: &str,
        env: &[(String, String)],
        resume: bool,
        initial_prompt: Option<&str>,
        // Where `env` puts a Codex tab that is not on the Default login.
        codex_instance: Option<CodexInstanceTab>,
        server_tx: tokio_mpsc::Sender<CliToServer>,
        replace_existing_host: bool,
    ) -> Result<Self> {
        let attempt = || codex_instance.as_ref().map(CodexInstanceTab::for_terminal);
        #[cfg(unix)]
        if crate::pane_host::persistent_hosting_available() {
            let existing = HostedTerminalHandle::adopt_existing(
                pane_id,
                session_id,
                attempt(),
                server_tx.clone(),
            )
            .context("existing pane host could not be adopted")?;
            if let Some(handle) = existing {
                let handle = Self::Hosted(handle);
                if !replace_existing_host {
                    return Ok(handle);
                }
                // Even an unregistered host must not bypass an explicit
                // executable selection by being silently adopted.
                handle.shutdown_for_reboot()?;
            }
            match HostedTerminalHandle::create(
                pane_id,
                session_id,
                conversation_id,
                provider,
                binary_path,
                cwd,
                env,
                resume,
                initial_prompt,
                attempt(),
                server_tx.clone(),
            ) {
                Ok(handle) => return Ok(Self::Hosted(handle)),
                // Creation may have reached the provider before failing.
                // Explicit replacement must not risk a second process.
                Err(error) if replace_existing_host => return Err(error),
                Err(error) => {
                    tracing::warn!(pane_id, %error, "persistent pane host launch failed; using direct PTY fallback")
                }
            }
        }

        Ok(Self::Direct(TerminalHandle::spawn(
            pane_id,
            session_id,
            conversation_id,
            provider,
            binary_path,
            cwd,
            env,
            resume,
            initial_prompt,
            attempt(),
            server_tx,
        )?))
    }

    pub fn write_bytes(&self, data: &[u8]) -> Result<()> {
        match self {
            Self::Direct(handle) => handle.write_bytes(data),
            #[cfg(unix)]
            Self::Hosted(handle) => handle.write_bytes(data),
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        match self {
            Self::Direct(handle) => handle.resize(cols, rows),
            #[cfg(unix)]
            Self::Hosted(handle) => handle.resize(cols, rows),
        }
    }

    pub fn instance_id(&self) -> Uuid {
        match self {
            Self::Direct(handle) => handle.instance_id(),
            #[cfg(unix)]
            Self::Hosted(handle) => handle.instance_id(),
        }
    }

    /// Process group that owns this pane's provider TUI. Its id is the pid
    /// of the provider the PTY owner started.
    ///
    /// On every Unix the OMP file checks use it: a report, a question or an
    /// autopilot file counts only when it names this pid. On Linux the
    /// transcript watcher also uses it to identify the exact codex rollout
    /// among several panes running in the same working directory.
    pub fn process_group_id(&self) -> Option<i32> {
        match self {
            Self::Direct(handle) => handle.process_group_id(),
            #[cfg(unix)]
            Self::Hosted(handle) => handle.process_group_id(),
        }
    }

    /// The Codex instance this terminal runs on. `None` on the Default login
    /// and for every other provider.
    pub fn codex_instance(&self) -> Option<&str> {
        let tab = match self {
            Self::Direct(handle) => &handle.codex_instance,
            #[cfg(unix)]
            Self::Hosted(handle) => &handle.codex_instance,
        };
        tab.as_ref().map(CodexInstanceTab::id)
    }

    /// Cached PTY lifecycle without constructing or copying a status message.
    pub fn lifecycle(&self) -> TerminalLifecycle {
        let lifecycle = match self {
            Self::Direct(handle) => &handle.lifecycle,
            #[cfg(unix)]
            Self::Hosted(handle) => &handle.lifecycle,
        };
        lifecycle
            .lock()
            .map(|state| state.0)
            .unwrap_or(TerminalLifecycle::Unknown)
    }

    /// Whether this CLI asked the runtime to end: a close, a provider reboot
    /// or a project stop. An exit seen without it is the provider ending by
    /// itself.
    pub fn shutdown_requested(&self) -> bool {
        let shutting_down = match self {
            Self::Direct(handle) => &handle.shutting_down,
            #[cfg(unix)]
            Self::Hosted(handle) => &handle.shutting_down,
        };
        shutting_down.load(Ordering::SeqCst)
    }

    pub fn state_message(&self, session_id: Uuid) -> CliToServer {
        match self {
            Self::Direct(handle) => handle.state_message(session_id),
            #[cfg(unix)]
            Self::Hosted(handle) => handle.state_message(session_id),
        }
    }

    pub fn shutdown(&self) {
        match self {
            Self::Direct(handle) => handle.shutdown(),
            #[cfg(unix)]
            Self::Hosted(handle) => handle.shutdown(),
        }
    }

    /// Explicit provider replacement must finish teardown before `spawn`,
    /// which would otherwise adopt an existing host instead of the new binary.
    ///
    /// Only OMP terminals are replaced this way, so there is no Codex
    /// instance to count out of.
    pub fn shutdown_for_reboot(&self) -> Result<()> {
        match self {
            Self::Direct(handle) => {
                let mut child = handle
                    .child
                    .lock()
                    .map_err(|_| anyhow::anyhow!("terminal child mutex poisoned"))?;
                if child
                    .try_wait()
                    .context("checking old terminal process")?
                    .is_none()
                {
                    // Do not suppress exit reporting until kill succeeds.
                    // The reader checks this flag while holding the child
                    // mutex, so it cannot race a failed teardown attempt.
                    child.kill().context("stopping old terminal process")?;
                    let was_shutting_down = handle.shutting_down.swap(true, Ordering::SeqCst);
                    if let Err(error) = child.wait() {
                        handle
                            .shutting_down
                            .store(was_shutting_down, Ordering::SeqCst);
                        return Err(error).context("waiting for old terminal process");
                    }
                }
                Ok(())
            }
            #[cfg(unix)]
            Self::Hosted(handle) => {
                let _ = handle.write_command(handle.end_command());
                crate::pane_host::terminate_tmux_host(&handle.descriptor)
                    .context("removing old terminal host")?;
                handle.shutting_down.store(true, Ordering::SeqCst);
                Ok(())
            }
        }
    }

    pub fn preservation(&self, pane_id: u32) -> shared::PanePreservationInfo {
        match self {
            Self::Direct(_) => shared::PanePreservationInfo {
                pane_id,
                mode: shared::PanePreservationMode::RestartRequiredOnCliReboot,
                runtime_id: None,
            },
            #[cfg(unix)]
            Self::Hosted(handle) => shared::PanePreservationInfo {
                pane_id,
                mode: shared::PanePreservationMode::LiveAdoptable,
                runtime_id: Some(handle.runtime_id()),
            },
        }
    }

    #[cfg(unix)]
    pub fn detach_for_reboot(&self) -> Result<()> {
        match self {
            Self::Direct(_) => Ok(()),
            Self::Hosted(handle) => handle.detach_for_reboot(),
        }
    }
}

#[cfg(unix)]
#[derive(Clone)]
pub struct HostedTerminalHandle {
    pane_id: u32,
    instance_id: Uuid,
    group: Option<ProviderGroup>,
    descriptor: crate::pane_host::RuntimeDescriptor,
    stream: Arc<Mutex<UnixStream>>,
    lifecycle: Arc<Mutex<(TerminalLifecycle, Option<String>)>>,
    runtime: Arc<Mutex<shared::TerminalRuntimeReconciliation>>,
    shutting_down: Arc<AtomicBool>,
    codex_instance: Option<CodexInstanceTab>,
    /// Whether the host's tmux session still exists, consulted when its
    /// socket closes without an exit frame. A field so a test can stand in
    /// for tmux.
    host_probe: HostLivenessProbe,
}

#[cfg(unix)]
type HostLivenessProbe = Arc<dyn Fn(&crate::pane_host::RuntimeDescriptor) -> bool + Send + Sync>;

#[cfg(unix)]
fn tmux_host_probe() -> HostLivenessProbe {
    Arc::new(crate::pane_host::runtime_is_live)
}

/// How long a freshly launched host gets to answer `Create` with `Adopted`.
/// The host spawns the provider before it answers, and a provider binary read
/// from NFS on a loaded machine has taken longer than the 5s this used to be.
#[cfg(unix)]
const HOST_LAUNCH_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[cfg(unix)]
impl HostedTerminalHandle {
    #[allow(clippy::too_many_arguments)]
    fn create(
        pane_id: u32,
        session_id: Uuid,
        conversation_id: Uuid,
        provider: &Provider,
        binary_path: &str,
        cwd: &str,
        env: &[(String, String)],
        resume: bool,
        initial_prompt: Option<&str>,
        codex_instance: Option<CodexInstanceTab>,
        server_tx: tokio_mpsc::Sender<CliToServer>,
    ) -> Result<Self> {
        let (descriptor, credential, _paths) = crate::pane_host::launch_host(
            session_id,
            pane_id,
            codex_instance.as_ref().map(CodexInstanceTab::login),
        )?;
        let handshake = (|| -> Result<Self> {
            let mut stream = crate::pane_host::connect_with_retry(
                &descriptor.socket_path,
                std::time::Duration::from_secs(15),
            )?;
            stream.set_read_timeout(Some(HOST_LAUNCH_HANDSHAKE_TIMEOUT))?;
            crate::pane_host::write_frame(
                &mut stream,
                &crate::pane_host::ControllerToHost::Create {
                    protocol_version: crate::pane_host::HOST_PROTOCOL_VERSION,
                    credential: credential.clone(),
                    project_id: session_id,
                    pane_id,
                    runtime_id: descriptor.runtime_id,
                    controller_id: Uuid::new_v4(),
                    controller_generation: descriptor.controller_generation,
                    provider: *provider,
                    binary_path: binary_path.to_string(),
                    cwd: cwd.to_string(),
                    env: env.to_vec(),
                    conversation_id,
                    resume,
                    initial_prompt: initial_prompt.map(ToString::to_string),
                },
            )?;
            Self::finish_attach(
                stream,
                descriptor.clone(),
                session_id,
                codex_instance,
                server_tx,
                false,
            )
        })();
        match handshake {
            Ok(handle) => Ok(handle),
            Err(error) => {
                // The tmux session already exists and the host inside it may
                // be about to spawn — or have spawned — the provider. Leaving
                // it there while the caller falls back to a direct PTY starts
                // a second agent on the same conversation, which is exactly
                // what happened when a host answered after the old 5s window.
                tracing::warn!(
                    pane_id,
                    %error,
                    session = %descriptor.session_name,
                    "pane-host launch handshake failed; tearing the host down"
                );
                if let Err(cleanup) = crate::pane_host::terminate_tmux_host(&descriptor) {
                    tracing::warn!(pane_id, %cleanup, "failed to tear down pane-host after launch failure");
                }
                Err(error)
            }
        }
    }

    fn adopt_existing(
        pane_id: u32,
        session_id: Uuid,
        codex_instance: Option<CodexInstanceTab>,
        server_tx: tokio_mpsc::Sender<CliToServer>,
    ) -> Result<Option<Self>> {
        // Adopting a host keeps the login its process started with, so one on
        // another login is ended first, or nothing starts.
        let login = codex_instance.as_ref().map(CodexInstanceTab::login);
        crate::pane_host::end_hosts_on_another_login(session_id, pane_id, login)?;
        let Some((_path, mut descriptor)) =
            crate::pane_host::descriptor_for_pane(session_id, pane_id)?
        else {
            return Ok(None);
        };
        if descriptor.project_id != session_id || descriptor.pane_id != pane_id {
            anyhow::bail!("pane-host descriptor identity mismatch");
        }
        // A descriptor may outlive a crashed tmux host by a few milliseconds.
        // It is safe to discard only when supervision proves the old runtime
        // no longer exists; a live-but-unreachable host must still fail closed
        // so we never start a duplicate autonomous provider.
        if !crate::pane_host::runtime_is_live(&descriptor) {
            if let Some(runtime_dir) = descriptor.socket_path.parent() {
                let _ = std::fs::remove_dir_all(runtime_dir);
            }
            tracing::warn!(
                pane_id,
                runtime_id = %descriptor.runtime_id,
                "discarded stale pane-host descriptor; provider will resume in a new runtime"
            );
            return Ok(None);
        }
        let credential = crate::pane_host::read_credential(&descriptor.credential_path)?;
        let mut stream = crate::pane_host::connect_with_retry(
            &descriptor.socket_path,
            std::time::Duration::from_secs(5),
        )?;
        stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
        descriptor.controller_generation = descriptor.controller_generation.saturating_add(1);
        crate::pane_host::write_frame(
            &mut stream,
            &crate::pane_host::ControllerToHost::Adopt {
                protocol_version: crate::pane_host::HOST_PROTOCOL_VERSION,
                credential,
                project_id: session_id,
                pane_id,
                runtime_id: descriptor.runtime_id,
                controller_id: Uuid::new_v4(),
                controller_generation: descriptor.controller_generation,
                // Replaying the full volatile ring is safe because the
                // server deduplicates stable instance/sequence pairs.
                acknowledged_seq: None,
            },
        )?;
        match Self::finish_attach(
            stream,
            descriptor.clone(),
            session_id,
            codex_instance,
            server_tx,
            true,
        ) {
            Ok(handle) => {
                if handle
                    .lifecycle
                    .lock()
                    .is_ok_and(|state| state.0 == TerminalLifecycle::Exited)
                {
                    handle.shutdown();
                    Ok(None)
                } else {
                    tracing::info!(pane_id, runtime_id = %descriptor.runtime_id, instance_id = %descriptor.instance_id, "adopted persistent terminal pane");
                    Ok(Some(handle))
                }
            }
            Err(error) => Err(error),
        }
    }

    fn finish_attach(
        mut stream: UnixStream,
        descriptor: crate::pane_host::RuntimeDescriptor,
        session_id: Uuid,
        codex_instance: Option<CodexInstanceTab>,
        server_tx: tokio_mpsc::Sender<CliToServer>,
        live_adopted: bool,
    ) -> Result<Self> {
        let adopted =
            crate::pane_host::read_frame::<crate::pane_host::HostToController>(&mut stream)?;
        let crate::pane_host::HostToController::Adopted {
            protocol_version,
            runtime_id,
            instance_id,
            process_group_id,
            lifecycle,
            status,
            oldest_seq,
            current_seq,
            truncated,
            ..
        } = adopted
        else {
            if let crate::pane_host::HostToController::Error { message } = adopted {
                anyhow::bail!("pane host rejected controller: {message}");
            }
            anyhow::bail!("pane host did not acknowledge adoption");
        };
        if protocol_version != crate::pane_host::HOST_PROTOCOL_VERSION
            || runtime_id != descriptor.runtime_id
            || instance_id != descriptor.instance_id
        {
            anyhow::bail!("pane-host adoption response identity mismatch");
        }
        stream.set_read_timeout(None)?;
        let group = process_group_id.map(|number| match crate::pane_host::peer_pid(&stream) {
            // The host has reaped an exited provider, possibly days ago.
            Some(host) if lifecycle != TerminalLifecycle::Exited => {
                ProviderGroup::led_by_child_of(host, number)
            }
            _ => ProviderGroup::unproven(number),
        });
        let reader = stream.try_clone()?;
        let lifecycle_state = Arc::new(Mutex::new((lifecycle, status.clone())));
        let runtime_state = Arc::new(Mutex::new(shared::TerminalRuntimeReconciliation {
            runtime_id: Some(runtime_id),
            oldest_seq,
            current_seq,
            truncated,
            live_adopted,
        }));
        let handle = Self {
            pane_id: descriptor.pane_id,
            instance_id,
            group,
            descriptor,
            stream: Arc::new(Mutex::new(stream)),
            lifecycle: lifecycle_state,
            runtime: runtime_state,
            shutting_down: Arc::new(AtomicBool::new(false)),
            codex_instance,
            host_probe: tmux_host_probe(),
        };
        handle.start_reader(session_id, reader, server_tx);
        tracing::info!(
            pane_id = handle.pane_id,
            runtime_id = %runtime_id,
            instance_id = %instance_id,
            host_protocol = protocol_version,
            oldest_seq,
            current_seq,
            truncated,
            live_adopted,
            "attached persistent terminal runtime"
        );
        Ok(handle)
    }

    fn start_reader(
        &self,
        session_id: Uuid,
        mut reader: UnixStream,
        server_tx: tokio_mpsc::Sender<CliToServer>,
    ) {
        let pane_id = self.pane_id;
        let instance_id = self.instance_id;
        let lifecycle = self.lifecycle.clone();
        let runtime = self.runtime.clone();
        let shutting_down = self.shutting_down.clone();
        let descriptor = self.descriptor.clone();
        let host_probe = self.host_probe.clone();
        let codex_instance = self.codex_instance.clone();
        let group = self.group.clone();
        let initial_runtime = runtime
            .lock()
            .map(|value| value.clone())
            .unwrap_or_default();
        let initial_state = lifecycle
            .lock()
            .map(|value| value.clone())
            .unwrap_or((TerminalLifecycle::Unknown, None));
        let _ = server_tx.try_send(CliToServer::TerminalState {
            session_id,
            pane_id,
            instance_id: Some(instance_id),
            lifecycle: initial_state.0,
            status: initial_state.1,
            runtime: Some(initial_runtime),
        });
        thread::Builder::new()
            .name(format!("apas-hosted-term-{pane_id}"))
            .spawn(move || loop {
                match crate::pane_host::read_frame::<crate::pane_host::HostToController>(
                    &mut reader,
                ) {
                    Ok(crate::pane_host::HostToController::Output { seq, data }) => {
                        if let Ok(mut metadata) = runtime.lock() {
                            metadata.current_seq = metadata.current_seq.max(seq);
                        }
                        let _ = server_tx.blocking_send(CliToServer::TerminalOutput {
                            session_id,
                            pane_id,
                            instance_id: Some(instance_id),
                            data_b64: base64::engine::general_purpose::STANDARD.encode(data),
                            seq,
                        });
                    }
                    Ok(crate::pane_host::HostToController::State {
                        lifecycle: next,
                        status,
                    }) => {
                        if let Ok(mut state) = lifecycle.lock() {
                            *state = (next, status.clone());
                        }
                        if next == TerminalLifecycle::Exited {
                            if let Some(codex) = departing(&codex_instance, group.as_ref()) {
                                codex.exited();
                            }
                        }
                        let metadata = runtime.lock().map(|value| value.clone()).ok();
                        let _ = server_tx.blocking_send(CliToServer::TerminalState {
                            session_id,
                            pane_id,
                            instance_id: Some(instance_id),
                            lifecycle: next,
                            status: status.clone(),
                            runtime: metadata,
                        });
                        if next == TerminalLifecycle::Exited {
                            let _ = server_tx.blocking_send(CliToServer::TerminalExited {
                                session_id,
                                pane_id,
                                instance_id: Some(instance_id),
                                status,
                            });
                        }
                    }
                    Ok(crate::pane_host::HostToController::Error { message }) => {
                        tracing::warn!(pane_id, %message, "pane-host controller error");
                        break;
                    }
                    Ok(crate::pane_host::HostToController::Adopted { .. }) => continue,
                    Err(error) => {
                        if !shutting_down.load(Ordering::Relaxed) {
                            // The socket closed without an `Exited` frame.
                            // Either the transport hiccupped and the host is
                            // still there to re-adopt, or the host process
                            // itself died — which nothing else reports, since
                            // the tmux pane carrying its stderr went with it.
                            // Supervision tells the two apart: a host lives in
                            // its own tmux session, so no session, no host.
                            let already_exited = lifecycle
                                .lock()
                                .map(|state| state.0 == TerminalLifecycle::Exited)
                                .unwrap_or(false);
                            if already_exited {
                                break;
                            }
                            let host_alive = host_probe(&descriptor);
                            let (next, status) = if host_alive {
                                tracing::info!(
                                    pane_id,
                                    %error,
                                    session = %descriptor.session_name,
                                    "pane-host controller detached; host still alive"
                                );
                                (
                                    TerminalLifecycle::Disconnected,
                                    format!("pane-host controller disconnected: {error}"),
                                )
                            } else {
                                let log = descriptor
                                    .socket_path
                                    .parent()
                                    .and_then(|dir| crate::pane_host::host_log_path(dir).ok());
                                tracing::warn!(
                                    pane_id,
                                    %error,
                                    session = %descriptor.session_name,
                                    runtime_id = %descriptor.runtime_id,
                                    log = ?log,
                                    "pane-host process is gone; reporting the pane exited"
                                );
                                // Its Codex lost its terminal and has no
                                // owner left that would end it.
                                if let Some(codex) = departing(&codex_instance, group.as_ref()) {
                                    codex.ended();
                                }
                                (
                                    TerminalLifecycle::Exited,
                                    format!(
                                        "pane-host process ended unexpectedly (tmux session {} is gone); reboot the pane to resume the conversation{}",
                                        descriptor.session_name,
                                        log.map(|path| format!("; its log is {}", path.display()))
                                            .unwrap_or_default()
                                    ),
                                )
                            };
                            if let Ok(mut state) = lifecycle.lock() {
                                *state = (next, Some(status.clone()));
                            }
                            let metadata = runtime.lock().map(|value| value.clone()).ok();
                            // The host socket is already gone, so waiting
                            // for the server channel cannot backpressure
                            // the host. Retaining this state in the channel
                            // also makes a reconnect report the pane as
                            // disconnected or exited rather than silently
                            // leaving its last Running/idle view.
                            let _ = server_tx.blocking_send(CliToServer::TerminalState {
                                session_id,
                                pane_id,
                                instance_id: Some(instance_id),
                                lifecycle: next,
                                status: Some(status.clone()),
                                runtime: metadata,
                            });
                            if next == TerminalLifecycle::Exited {
                                let _ = server_tx.blocking_send(CliToServer::TerminalExited {
                                    session_id,
                                    pane_id,
                                    instance_id: Some(instance_id),
                                    status: Some(status),
                                });
                            }
                        }
                        break;
                    }
                }
            })
            .expect("failed to spawn pane-host reader");
    }

    fn write_command(&self, command: crate::pane_host::ControllerToHost) -> Result<()> {
        let mut stream = self
            .stream
            .lock()
            .map_err(|_| anyhow::anyhow!("pane-host stream mutex poisoned"))?;
        crate::pane_host::write_frame(&mut stream, &command)
    }

    pub fn write_bytes(&self, data: &[u8]) -> Result<()> {
        self.write_command(crate::pane_host::ControllerToHost::Input {
            data: data.to_vec(),
        })
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        if cols == 0 || rows == 0 {
            anyhow::bail!("terminal size must be non-zero");
        }
        self.write_command(crate::pane_host::ControllerToHost::Resize { cols, rows })
    }

    pub fn instance_id(&self) -> Uuid {
        self.instance_id
    }

    pub fn runtime_id(&self) -> Uuid {
        self.descriptor.runtime_id
    }

    pub fn process_group_id(&self) -> Option<i32> {
        self.group.as_ref().map(ProviderGroup::number)
    }

    pub fn state_message(&self, session_id: Uuid) -> CliToServer {
        let (lifecycle, status) = self.lifecycle.lock().map(|value| value.clone()).unwrap_or((
            TerminalLifecycle::Unknown,
            Some("pane-host lifecycle unavailable".to_string()),
        ));
        CliToServer::TerminalState {
            session_id,
            pane_id: self.pane_id,
            instance_id: Some(self.instance_id),
            lifecycle,
            status,
            runtime: self.runtime.lock().map(|value| value.clone()).ok(),
        }
    }

    pub fn detach_for_reboot(&self) -> Result<()> {
        self.write_command(crate::pane_host::ControllerToHost::Detach { reboot: true })
    }

    /// What asks the host to end its provider.
    fn end_command(&self) -> crate::pane_host::ControllerToHost {
        let exited = self
            .lifecycle
            .lock()
            .is_ok_and(|state| state.0 == TerminalLifecycle::Exited);
        if exited {
            crate::pane_host::ControllerToHost::EndExited
        } else {
            crate::pane_host::ControllerToHost::Shutdown
        }
    }

    pub fn shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        let codex = departing(&self.codex_instance, self.group.as_ref());
        let _ = self.write_command(self.end_command());
        if let Err(error) = crate::pane_host::terminate_tmux_host(&self.descriptor) {
            tracing::warn!(pane_id = self.pane_id, %error, "failed to clean pane-host tmux session");
        }
        if let Some(codex) = codex {
            codex.ended();
        }
    }
}

/// See [`CodexInstanceTab::leave`]. `None` for a terminal on no instance.
fn departing(
    codex_instance: &Option<CodexInstanceTab>,
    group: Option<&ProviderGroup>,
) -> Option<DepartingCodex> {
    codex_instance.as_ref()?.leave(group)
}

/// Bytes pulled from the pty per read. Large enough that a TUI redraw
/// usually lands in one frame, small enough to stay interactive.
const READ_CHUNK_BYTES: usize = 8 * 1024;

/// Fallback size used between spawn and the browser's first
/// `TerminalResize`. A TUI that renders at 80x24 and then reflows is
/// normal; starting at 0x0 is not (some TUIs divide by the row count).
const DEFAULT_COLS: u16 = 80;
const DEFAULT_ROWS: u16 = 24;

/// Which binaries a terminal pane may host.
///
/// Deliberately not every [`Provider`]: Claude, Codex, OpenCode, and OMP have
/// documented interactive TUIs and resume flows that APAS can safely drive
/// through a bare pty. Returning `None` here makes the caller reject the pane
/// rather than spawn something that paints garbage into xterm.js.
///
/// Pi used to be hosted here and was retired; OMP, which is derived from it,
/// stays. A saved Pi tab is never launched.
pub fn terminal_binary_for(provider: &Provider) -> Option<&'static str> {
    #[allow(deprecated)]
    match provider {
        Provider::Claude => Some("claude"),
        Provider::Codex => Some("codex"),
        Provider::Opencode => Some("opencode"),
        Provider::Antigravity => Some("agy"),
        Provider::Omp => Some("omp"),
        Provider::Minimax
        | Provider::Glm
        | Provider::Deepseek
        | Provider::CursorAgent
        | Provider::Pi => None,
    }
}

/// The default user install may be outside the daemon's PATH.
pub(crate) fn installed_antigravity() -> Option<std::path::PathBuf> {
    dirs::home_dir()
        .map(|home| home.join(".local/bin/agy"))
        .filter(|path| crate::omp_install::is_executable_file(path))
}

/// A bare agy here means the default executable was missing. Run the
/// installer in the PTY and replace it with agy upon successful installation.
pub(crate) fn terminal_command(provider: &Provider, binary_path: &str) -> CommandBuilder {
    if *provider == Provider::Antigravity && binary_path == "agy" {
        let mut cmd = CommandBuilder::new("/bin/bash");
        cmd.arg("-c");
        cmd.arg(include_str!("../../../scripts/install-antigravity.sh"));
        cmd.arg("apas-antigravity");
        cmd.arg("--exec");
        return cmd;
    }
    CommandBuilder::new(binary_path)
}

/// OMP's private per-pane session directory arguments.
///
/// Passed on every launch, fresh or resumed, because the directory *is* the
/// pane's identity: OMP has no `--session-id`, so without this a sibling pane
/// in the same working directory would share, and `--continue` would resume,
/// whichever session was written most recently by any of them.
fn omp_session_args(conversation_id: Uuid) -> Vec<String> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let dir = crate::transcript::omp_session_dir(&home, conversation_id);
    // OMP creates the directory itself; creating it here too keeps the
    // transcript watcher from logging a missing path before the first turn.
    let _ = std::fs::create_dir_all(&dir);
    vec!["--session-dir".to_string(), dir.display().to_string()]
}

/// The provider's own "pick up where we left off" arguments.
///
/// Claude must receive the pane's exact pinned id. `--continue` is not an
/// equivalent: it selects the most recent conversation for the cwd, which can
/// belong to another pane while APAS continues watching this pane's pinned
/// transcript. Codex's `resume` remains a subcommand and therefore must be
/// appended before its permission flag. Its exact id is included only after
/// that UUID has been found in a real local user rollout; older APAS versions
/// stored a random pane UUID here, and passing that would replace a usable
/// picker with a failed resume. OpenCode's `--continue` selects the newest
/// session for the pane's working directory.
fn resume_args_for(
    provider: &Provider,
    conversation_id: Uuid,
    verified_codex_session_id: Option<Uuid>,
) -> Vec<String> {
    match provider {
        Provider::Claude => vec!["--resume".to_string(), conversation_id.to_string()],
        Provider::Codex => {
            let mut args = vec!["resume".to_string()];
            if let Some(session_id) = verified_codex_session_id {
                args.push(session_id.to_string());
            }
            args
        }
        Provider::Opencode => vec!["--continue".to_string()],
        // The session directory is added for every OMP launch below, so
        // resuming only has to say which session inside it to pick up.
        Provider::Omp => vec!["--continue".to_string()],
        _ => Vec::new(),
    }
}

/// The provider's "don't stop to ask me" flag.
///
/// A terminal pane is driven from a browser, so an interactive approval prompt
/// is a dead end in practice: the TUI blocks until someone notices the tab.
/// Agent panes already launch with exactly these flags (see
/// `build_agent_args`), so this makes the two pane kinds behave consistently
/// rather than introducing a new policy.
///
/// Verified present on the *interactive* forms of all hostable binaries, not
/// just their headless modes. That matters because an unrecognised flag does
/// not degrade; it fails the spawn outright.
fn permission_bypass_flag_for(provider: &Provider) -> Option<&'static str> {
    match provider {
        Provider::Claude | Provider::Antigravity => Some("--dangerously-skip-permissions"),
        Provider::Codex => Some("--dangerously-bypass-approvals-and-sandbox"),
        // Official OpenCode auto mode approves requests that are not
        // explicitly denied by the user's own permission configuration.
        Provider::Opencode => Some("--auto"),
        // OMP has approval prompts, so it needs the same treatment as the
        // others: a browser-driven pane cannot answer one.
        Provider::Omp => Some("--auto-approve"),
        _ => None,
    }
}

/// The variable that moves Codex to another home. APAS sets it only on tabs of
/// a Codex instance.
pub(crate) const CODEX_HOME_ENV: &str = "CODEX_HOME";

/// The Codex home of a launch with these variables: the instance's, or the
/// Default login's when none is set.
fn codex_home_in(env: &[(String, String)]) -> Option<crate::transcript::CodexHome> {
    match env.iter().rfind(|(name, _)| name == CODEX_HOME_ENV) {
        Some((_, path)) => Some(crate::transcript::CodexHome::at(path)),
        None => crate::transcript::CodexHome::default_login(),
    }
}

/// Provider-specific interactive CLI arguments, separated from pty setup so
/// tests can pin the exact command line without spawning a real agent.
pub(crate) fn terminal_args_for(
    provider: &Provider,
    conversation_id: Uuid,
    resume: bool,
    initial_prompt: Option<&str>,
    // Claude's `SessionStart` hook, which reports the transcript this pane is
    // actually writing. Settings layers merge, so this adds the hook without
    // disturbing anything its owner configured.
    settings_path: Option<&std::path::Path>,
    // What this launch sets in the provider's environment. A Codex instance's
    // tab finds its conversations in the `CODEX_HOME` named here.
    env: &[(String, String)],
) -> Vec<String> {
    let mut args = Vec::new();
    if matches!(provider, Provider::Claude) {
        if let Some(settings) = settings_path {
            args.push("--settings".to_string());
            args.push(settings.display().to_string());
        }
    }
    // Ahead of `--continue`, so the directory is already selected when OMP
    // resolves which session that refers to.
    if matches!(provider, Provider::Omp) {
        args.extend(omp_session_args(conversation_id));
    }
    if resume {
        let verified_codex_session_id = if matches!(provider, Provider::Codex) {
            codex_home_in(env)
                .filter(|home| crate::transcript::codex_user_session_exists(home, conversation_id))
                .map(|_| conversation_id)
        } else {
            None
        };
        args.extend(resume_args_for(
            provider,
            conversation_id,
            verified_codex_session_id,
        ));
    }
    if let Some(flag) = permission_bypass_flag_for(provider) {
        args.push(flag.to_string());
    }
    if !resume {
        // Pin Claude before the positional prompt. Besides preserving the
        // long-standing Claude command shape, this keeps the prompt last so
        // it cannot accidentally absorb a following option-like token.
        if matches!(provider, Provider::Claude) {
            args.push("--session-id".to_string());
            args.push(conversation_id.to_string());
        }
        if let Some(prompt) = initial_prompt
            .map(str::trim)
            .filter(|prompt| !prompt.is_empty())
        {
            // OpenCode's positional argument is the project path. Its initial
            // instruction must use --prompt; Claude and Codex accept the
            // instruction positionally.
            if matches!(provider, Provider::Opencode) {
                args.push("--prompt".to_string());
            } else if matches!(provider, Provider::Antigravity) {
                args.push("--prompt-interactive".to_string());
            }
            args.push(prompt.to_string());
        }
    }
    args
}

/// A running pty and the handles needed to drive it.
///
/// Cloneable so the message-routing loop can hold one while the reader
/// thread owns another; all shared state is behind `Arc`.
#[derive(Clone)]
pub struct TerminalHandle {
    pane_id: u32,
    /// Stable for exactly one spawned provider process, including across
    /// any number of CLI WebSocket reconnects.
    instance_id: Uuid,
    /// Writer half of the pty master. Keystrokes go here.
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    /// Master pty, retained for `TIOCSWINSZ` on resize.
    master: Arc<Mutex<Box<dyn MasterPty + Send>>>,
    child: Arc<Mutex<Box<dyn portable_pty::Child + Send + Sync>>>,
    /// Per-pane monotonic chunk counter shared with the reader thread.
    seq: Arc<AtomicU64>,
    /// Set by [`TerminalHandle::shutdown`] so the reader thread exits
    /// quietly instead of reporting the kill as an unexpected exit.
    shutting_down: Arc<AtomicBool>,
    /// Last size we applied, so a redundant resize doesn't churn the TUI.
    last_size: Arc<Mutex<(u16, u16)>>,
    /// Retained after the reader exits so a later reconnect can report a
    /// dead provider even though no browser saw the live exit event.
    lifecycle: Arc<Mutex<(TerminalLifecycle, Option<String>)>>,
    group: Option<ProviderGroup>,
    codex_instance: Option<CodexInstanceTab>,
}

impl TerminalHandle {
    /// Allocate a pty, spawn `provider`'s interactive TUI in it, and start
    /// streaming output to the server.
    ///
    /// `cwd` should already account for an isolated worktree when the pane
    /// has one — this function does not resolve worktrees.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        pane_id: u32,
        session_id: Uuid,
        // The pane's own conversation id, pinned so its transcript can be
        // located deterministically.
        claude_session_id: Uuid,
        provider: &Provider,
        binary_path: &str,
        cwd: &str,
        env: &[(String, String)],
        resume: bool,
        initial_prompt: Option<&str>,
        codex_instance: Option<CodexInstanceTab>,
        server_tx: tokio_mpsc::Sender<CliToServer>,
    ) -> Result<Self> {
        let pty = native_pty_system();
        let pair = pty
            .openpty(PtySize {
                rows: DEFAULT_ROWS,
                cols: DEFAULT_COLS,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("failed to allocate pty for terminal pane")?;

        let mut hook_env = env.to_vec();
        let settings =
            crate::claude_session_hook::prepare(provider, session_id, pane_id, &mut hook_env);
        let extension = crate::omp_activity::prepare(
            provider,
            session_id,
            pane_id,
            claude_session_id,
            &mut hook_env,
        );
        let env: &[(String, String)] = &hook_env;

        let mut cmd = terminal_command(provider, binary_path);
        if let Some(extension) = extension {
            cmd.arg("--extension");
            cmd.arg(extension);
        }
        // Order matters: codex's resume marker is a subcommand (`codex
        // resume`) and its bypass flag follows it. The helper also prevents
        // treating OpenCode's initial instruction as its positional project
        // path.
        for arg in terminal_args_for(
            provider,
            claude_session_id,
            resume,
            initial_prompt,
            settings.as_deref(),
            env,
        ) {
            cmd.arg(arg);
        }
        cmd.cwd(cwd);
        // A TUI keys its capabilities off TERM. Without this it inherits
        // whatever the daemon-spawned CLI had — often `dumb`, which makes
        // the provider can fall back to a line-mode renderer that looks broken
        // in xterm.js. COLORTERM is what unlocks 24-bit colour.
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        for (k, v) in env {
            cmd.env(k, v);
        }

        let child = pair
            .slave
            .spawn_command(cmd)
            .with_context(|| format!("failed to spawn {binary_path} in pty"))?;

        // Drop the slave in the parent: while we hold it open the pty
        // never signals EOF, so the reader thread would hang forever
        // after the child exits instead of reporting the exit.
        drop(pair.slave);

        let reader = pair
            .master
            .try_clone_reader()
            .context("failed to clone pty reader")?;
        let writer = pair
            .master
            .take_writer()
            .context("failed to take pty writer")?;

        // Before the reader starts, which reaps the child.
        let group = child
            .process_id()
            .and_then(|pid| i32::try_from(pid).ok())
            .map(|pid| ProviderGroup::led_by_child_of(std::process::id() as i32, pid));
        let handle = Self {
            pane_id,
            instance_id: Uuid::new_v4(),
            writer: Arc::new(Mutex::new(writer)),
            master: Arc::new(Mutex::new(pair.master)),
            child: Arc::new(Mutex::new(child)),
            seq: Arc::new(AtomicU64::new(0)),
            shutting_down: Arc::new(AtomicBool::new(false)),
            last_size: Arc::new(Mutex::new((DEFAULT_COLS, DEFAULT_ROWS))),
            lifecycle: Arc::new(Mutex::new((TerminalLifecycle::Running, None))),
            group,
            codex_instance,
        };

        handle.start_reader(session_id, reader, server_tx);

        tracing::info!(
            pane_id,
            binary = %binary_path,
            cwd = %cwd,
            resume,
            "spawned terminal pane"
        );
        Ok(handle)
    }

    /// Pump pty output to the server on a dedicated OS thread.
    ///
    /// A blocking read is the only portable way to drain a pty, so this
    /// cannot live on the tokio runtime; `blocking_send` applies real
    /// backpressure instead of dropping frames, which matters because a
    /// dropped chunk mid-escape-sequence corrupts the emulator.
    fn start_reader(
        &self,
        session_id: Uuid,
        mut reader: Box<dyn Read + Send>,
        server_tx: tokio_mpsc::Sender<CliToServer>,
    ) {
        let pane_id = self.pane_id;
        let seq = Arc::clone(&self.seq);
        let shutting_down = Arc::clone(&self.shutting_down);
        let child = Arc::clone(&self.child);
        let lifecycle = Arc::clone(&self.lifecycle);
        let instance_id = self.instance_id;
        let codex_instance = self.codex_instance.clone();
        let group = self.group.clone();

        thread::Builder::new()
            .name(format!("apas-term-{pane_id}"))
            .spawn(move || {
                // Announce the generation from this blocking thread before it
                // can emit output. `spawn` may itself run inside tokio, where
                // `blocking_send` would panic.
                let _ = server_tx.blocking_send(CliToServer::TerminalState {
                    session_id,
                    pane_id,
                    instance_id: Some(instance_id),
                    lifecycle: TerminalLifecycle::Running,
                    status: None,
                    runtime: None,
                });
                let mut buf = vec![0u8; READ_CHUNK_BYTES];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            let data_b64 =
                                base64::engine::general_purpose::STANDARD.encode(&buf[..n]);
                            let msg = CliToServer::TerminalOutput {
                                session_id,
                                pane_id,
                                instance_id: Some(instance_id),
                                data_b64,
                                seq: seq.fetch_add(1, Ordering::Relaxed),
                            };
                            if server_tx.blocking_send(msg).is_err() {
                                // Server channel closed — the CLI is
                                // shutting down; nothing left to send to.
                                return;
                            }
                        }
                        Err(e) => {
                            // EIO on a pty master is the normal way a
                            // Linux read reports "child hung up", not a
                            // fault worth surfacing.
                            if e.kind() != std::io::ErrorKind::Other {
                                tracing::debug!(pane_id, error = %e, "terminal pty read ended");
                            }
                            break;
                        }
                    }
                }

                let status = {
                    let child = child.lock().ok();
                    if shutting_down.load(Ordering::SeqCst) {
                        return;
                    }
                    child
                        .and_then(|mut c| c.wait().ok())
                        .map(|s| format!("exited with status {s:?}"))
                };

                if let Ok(mut state) = lifecycle.lock() {
                    *state = (TerminalLifecycle::Exited, status.clone());
                }
                if let Some(codex) = departing(&codex_instance, group.as_ref()) {
                    codex.exited();
                }

                tracing::info!(pane_id, ?status, "terminal pane process ended");
                let _ = server_tx.blocking_send(CliToServer::TerminalState {
                    session_id,
                    pane_id,
                    instance_id: Some(instance_id),
                    lifecycle: TerminalLifecycle::Exited,
                    status: status.clone(),
                    runtime: None,
                });
                let _ = server_tx.blocking_send(CliToServer::TerminalExited {
                    session_id,
                    pane_id,
                    instance_id: Some(instance_id),
                    status,
                });
            })
            .expect("failed to spawn terminal reader thread");
    }

    /// Write raw keystrokes to the pty master.
    pub fn write_bytes(&self, data: &[u8]) -> Result<()> {
        let mut writer = self
            .writer
            .lock()
            .map_err(|_| anyhow::anyhow!("terminal writer mutex poisoned"))?;
        writer.write_all(data).context("pty write failed")?;
        writer.flush().context("pty flush failed")?;
        Ok(())
    }

    /// Resize the pty so the hosted TUI re-lays-out to match the browser
    /// viewport. No-ops when the size is unchanged — xterm.js fires fit()
    /// on every container mutation and a redundant `TIOCSWINSZ` makes
    /// full-screen TUIs repaint for nothing.
    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let cols = cols.max(1);
        let rows = rows.max(1);
        {
            let mut last = self
                .last_size
                .lock()
                .map_err(|_| anyhow::anyhow!("terminal size mutex poisoned"))?;
            if *last == (cols, rows) {
                return Ok(());
            }
            *last = (cols, rows);
        }
        let master = self
            .master
            .lock()
            .map_err(|_| anyhow::anyhow!("terminal master mutex poisoned"))?;
        master
            .resize(PtySize {
                rows,
                cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .context("pty resize failed")?;
        Ok(())
    }

    pub fn instance_id(&self) -> Uuid {
        self.instance_id
    }

    pub(crate) fn provider_pid(&self) -> Option<u32> {
        self.child.lock().ok().and_then(|child| child.process_id())
    }

    pub fn process_group_id(&self) -> Option<i32> {
        self.provider_pid().and_then(|pid| i32::try_from(pid).ok())
    }

    /// Reconcile the child before reporting cached lifecycle. Usually the
    /// reader thread records an exit first; `try_wait` closes the smaller
    /// race where reconnect lands after process death but before pty EOF.
    pub fn state_message(&self, session_id: Uuid) -> CliToServer {
        let already_exited = self
            .lifecycle
            .lock()
            .map(|state| state.0 == TerminalLifecycle::Exited)
            .unwrap_or(false);
        if !already_exited && !self.shutting_down.load(Ordering::Relaxed) {
            let observed = self
                .child
                .lock()
                .ok()
                .and_then(|mut child| child.try_wait().ok().flatten())
                .map(|status| format!("exited with status {status:?}"));
            if let Some(status) = observed {
                if let Ok(mut state) = self.lifecycle.lock() {
                    *state = (TerminalLifecycle::Exited, Some(status));
                }
            }
        }
        self.state_message_from_cache(session_id)
    }

    fn state_message_from_cache(&self, session_id: Uuid) -> CliToServer {
        let (lifecycle, status) = self.lifecycle.lock().map(|state| state.clone()).unwrap_or((
            TerminalLifecycle::Unknown,
            Some("terminal lifecycle lock poisoned".to_string()),
        ));
        CliToServer::TerminalState {
            session_id,
            pane_id: self.pane_id,
            instance_id: Some(self.instance_id),
            lifecycle,
            status,
            runtime: None,
        }
    }

    /// Kill the hosted process and stop the reader thread.
    ///
    /// Marks `shutting_down` first so the reader treats the resulting EOF
    /// as intentional and skips the `TerminalExited` report — the pane is
    /// being torn down, so the web has nothing to act on.
    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::Relaxed);
        let codex = departing(&self.codex_instance, self.group.as_ref());
        if let Ok(mut child) = self.child.lock() {
            provider_group::end_child(child.as_mut());
        }
        if let Some(codex) = codex {
            codex.ended();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[allow(deprecated)]
    fn only_verified_interactive_clis_can_host_a_terminal() {
        assert_eq!(terminal_binary_for(&Provider::Claude), Some("claude"));
        assert_eq!(terminal_binary_for(&Provider::Codex), Some("codex"));
        assert_eq!(terminal_binary_for(&Provider::Opencode), Some("opencode"));
        assert_eq!(terminal_binary_for(&Provider::Omp), Some("omp"));
        for p in [
            Provider::Minimax,
            Provider::Glm,
            Provider::Deepseek,
            Provider::CursorAgent,
            // Retired: a saved Pi tab must never be launched.
            Provider::Pi,
        ] {
            assert_eq!(
                terminal_binary_for(&p),
                None,
                "{p:?} must not be offered as a terminal host"
            );
        }
    }

    #[test]
    fn antigravity_stays_interactive_and_does_not_resume_another_tabs_conversation() {
        let provider = Provider::Antigravity;
        assert_eq!(terminal_binary_for(&provider), Some("agy"));
        let args = terminal_args_for(
            &provider,
            Uuid::nil(),
            false,
            Some("inspect this change"),
            None,
            &[],
        );
        assert_eq!(
            args,
            [
                "--dangerously-skip-permissions",
                "--prompt-interactive",
                "inspect this change"
            ]
        );
        assert_eq!(
            terminal_args_for(&provider, Uuid::nil(), true, None, None, &[]),
            ["--dangerously-skip-permissions"]
        );
        assert_eq!(
            terminal_command(&provider, "/opt/agy").get_argv(),
            &[std::ffi::OsString::from("/opt/agy")]
        );
        assert_eq!(
            terminal_command(&provider, "agy")
                .get_argv()
                .last()
                .unwrap(),
            "--exec"
        );
    }

    #[test]
    fn every_terminal_host_launches_without_permission_prompts() {
        // A terminal pane is driven from a browser; an approval prompt there
        // just blocks until someone notices the tab. Any provider we are
        // willing to host must therefore have a bypass flag.
        for p in [
            Provider::Claude,
            Provider::Codex,
            Provider::Opencode,
            Provider::Antigravity,
            Provider::Omp,
        ] {
            assert!(
                terminal_binary_for(&p).is_some(),
                "{p:?} should be hostable"
            );
            assert!(
                permission_bypass_flag_for(&p).is_some(),
                "{p:?} is hostable but would stop to ask for permission"
            );
        }
    }

    #[test]
    #[allow(deprecated)]
    fn non_hostable_providers_get_no_flags_at_all() {
        // An unrecognised flag fails the spawn outright rather than degrading,
        // so providers we have not verified get nothing.
        for p in [
            Provider::Minimax,
            Provider::Glm,
            Provider::Deepseek,
            Provider::CursorAgent,
            Provider::Pi,
        ] {
            assert_eq!(permission_bypass_flag_for(&p), None, "{p:?}");
            assert!(resume_args_for(&p, Uuid::nil(), None).is_empty(), "{p:?}");
        }
        // Pi was hostable once and pinned `--session-id`. Retired, it gets no
        // arguments of any kind, fresh or resumed.
        for resume in [false, true] {
            assert!(
                terminal_args_for(&Provider::Pi, Uuid::nil(), resume, None, None, &[]).is_empty(),
                "resume: {resume}"
            );
        }
    }

    #[test]
    fn restore_uses_provider_resume_arguments_without_losing_claude_identity() {
        // `resume` is a subcommand for codex, not a flag, so the bypass flag
        // has to come after it -- `codex resume --dangerously-...`, never
        // `codex --dangerously-... resume`. Claude's are both top-level flags
        // and order-insensitive. Pinning the relative order here because the
        // spawn builds them in sequence and a swap only fails at runtime.
        let conversation_id = Uuid::parse_str("11111111-2222-4333-8444-555555555555").unwrap();
        assert_eq!(
            resume_args_for(&Provider::Codex, conversation_id, None),
            vec!["resume".to_string()]
        );
        assert_eq!(
            resume_args_for(&Provider::Codex, conversation_id, Some(conversation_id)),
            vec!["resume".to_string(), conversation_id.to_string()],
        );
        assert!(
            !resume_args_for(&Provider::Codex, conversation_id, Some(conversation_id))
                .iter()
                .any(|arg| arg == "--last"),
            "shared-cwd panes must never guess at the most recent Codex session",
        );
        assert_eq!(
            permission_bypass_flag_for(&Provider::Codex),
            Some("--dangerously-bypass-approvals-and-sandbox")
        );
        assert_eq!(
            resume_args_for(&Provider::Claude, conversation_id, None),
            vec!["--resume".to_string(), conversation_id.to_string()]
        );
        assert_eq!(
            permission_bypass_flag_for(&Provider::Claude),
            Some("--dangerously-skip-permissions")
        );
        assert_eq!(
            terminal_args_for(
                &Provider::Opencode,
                conversation_id,
                false,
                Some("fix the test"),
                None,
                &[],
            ),
            vec!["--auto", "--prompt", "fix the test"]
        );
        assert_eq!(
            terminal_args_for(
                &Provider::Opencode,
                conversation_id,
                true,
                Some("must not replay"),
                None,
                &[],
            ),
            vec!["--continue", "--auto"]
        );
    }

    #[test]
    fn omp_owns_a_private_session_directory_and_bypasses_approvals() {
        let conversation_id = Uuid::parse_str("11111111-2222-4333-8444-666666666666").unwrap();
        let Some(home) = dirs::home_dir() else {
            return;
        };
        let dir = crate::transcript::omp_session_dir(&home, conversation_id)
            .display()
            .to_string();

        // Fresh launch: the directory is selected before anything else, and
        // the prompt stays last so it cannot absorb a following token.
        assert_eq!(
            terminal_args_for(
                &Provider::Omp,
                conversation_id,
                false,
                Some("fix the test"),
                None,
                &[],
            ),
            vec![
                "--session-dir".to_string(),
                dir.clone(),
                "--auto-approve".to_string(),
                "fix the test".to_string(),
            ]
        );

        // Resume: same directory, plus --continue. The directory must come
        // first, or --continue would resolve against the default store and
        // could pick up another pane's session.
        let resumed = terminal_args_for(
            &Provider::Omp,
            conversation_id,
            true,
            Some("ignored"),
            None,
            &[],
        );
        assert_eq!(
            resumed,
            vec![
                "--session-dir".to_string(),
                dir.clone(),
                "--continue".to_string(),
                "--auto-approve".to_string(),
            ]
        );
        assert!(
            !resumed.iter().any(|arg| arg == "ignored"),
            "a resumed pane must not replay its original prompt"
        );

        // Two panes never share a directory, which is what replaces the
        // `--session-id` pinning OMP does not have.
        let other = Uuid::parse_str("11111111-2222-4333-8444-777777777777").unwrap();
        assert_ne!(
            crate::transcript::omp_session_dir(&home, other),
            crate::transcript::omp_session_dir(&home, conversation_id)
        );
    }

    #[test]
    fn pty_streams_output_and_reports_exit() {
        // Spawning a Claude pane now writes its session-hook settings into the
        // runtime tree, so point that at a temporary directory — and take the
        // lock the other environment-mutating tests use, since relocating it
        // under a sibling test is exactly what corrupted them before.
        let _env = crate::project::test_support::env_lock();
        let runtime = tempfile::tempdir().unwrap();
        let previous_runtime = std::env::var_os("XDG_RUNTIME_DIR");
        std::env::set_var("XDG_RUNTIME_DIR", runtime.path());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (tx, mut rx) = tokio_mpsc::channel(64);
            let session_id = Uuid::new_v4();
            let conv_id = Uuid::new_v4();
            let handle = TerminalHandle::spawn(
                7,
                session_id,
                conv_id,
                &Provider::Claude,
                "/bin/echo",
                "/tmp",
                &[],
                false,
                Some("diagnose the failing test"),
                None,
                tx,
            )
            .expect("spawn pty");
            let instance_id = handle.instance_id();

            let mut collected = Vec::new();
            let mut exited = false;
            let mut running_state_seen = false;
            let mut exited_state_seen = false;
            while let Some(msg) = rx.recv().await {
                match msg {
                    CliToServer::TerminalOutput {
                        pane_id,
                        instance_id: got_instance,
                        data_b64,
                        session_id: got,
                        ..
                    } => {
                        assert_eq!(pane_id, 7);
                        assert_eq!(got, session_id);
                        assert_eq!(got_instance, Some(instance_id));
                        collected.extend(
                            base64::engine::general_purpose::STANDARD
                                .decode(data_b64)
                                .unwrap(),
                        );
                    }
                    CliToServer::TerminalState {
                        pane_id,
                        instance_id: got_instance,
                        lifecycle,
                        ..
                    } => {
                        assert_eq!(pane_id, 7);
                        assert_eq!(got_instance, Some(instance_id));
                        match lifecycle {
                            TerminalLifecycle::Running => running_state_seen = true,
                            TerminalLifecycle::Exited => exited_state_seen = true,
                            other => panic!("unexpected lifecycle: {other:?}"),
                        }
                    }
                    CliToServer::TerminalExited {
                        pane_id,
                        instance_id: got_instance,
                        ..
                    } => {
                        assert_eq!(pane_id, 7);
                        assert_eq!(got_instance, Some(instance_id));
                        exited = true;
                        break;
                    }
                    other => panic!("unexpected message: {other:?}"),
                }
            }

            assert!(exited, "reader never reported the child exit");
            assert!(running_state_seen, "spawn never reported running state");
            assert!(exited_state_seen, "reader never retained exited state");
            match handle.state_message(session_id) {
                CliToServer::TerminalState {
                    instance_id: got_instance,
                    lifecycle,
                    ..
                } => {
                    assert_eq!(got_instance, Some(instance_id));
                    assert_eq!(lifecycle, TerminalLifecycle::Exited);
                }
                other => panic!("unexpected state report: {other:?}"),
            }
            // `/bin/echo` prints its argv, so this doubles as end-to-end proof
            // that the flags actually reach the spawned process — not just that
            // the mapping functions return them. The pty turns the trailing
            // newline into CRLF, which is what xterm.js expects, so compare
            // against the trimmed line.
            //
            // `--session-id` is the load-bearing one: it pins claude's
            // conversation id to the pane's, which is the only reason the
            // pane's transcript can be located exactly rather than guessed.
            let argv = String::from_utf8_lossy(&collected).trim_end().to_string();
            // The settings path is a runtime directory, so match its shape
            // rather than its text; everything after it is exact.
            let (settings, rest) = argv
                .split_once(' ')
                .map(|(flag, rest)| (flag, rest))
                .expect("argv has a settings flag");
            assert_eq!(settings, "--settings");
            let (settings_path, rest) = rest.split_once(' ').expect("argv has a settings path");
            assert!(
                settings_path.ends_with("claude-settings.json"),
                "the pane's own settings file: {settings_path}"
            );
            assert_eq!(
                rest,
                format!(
                    "--dangerously-skip-permissions --session-id {conv_id} diagnose the failing test"
                ),
            );
            handle.shutdown();
        });

        match previous_runtime {
            Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }
    }

    /// A user conversation in `codex_home`, as Codex records it.
    fn record_codex_session(codex_home: &std::path::Path) -> Uuid {
        let id = Uuid::new_v4();
        let day = codex_home.join("sessions/2026/12/28");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join(format!("rollout-{id}.jsonl")),
            serde_json::json!({
                "timestamp": "2026-12-28T00:00:00Z",
                "type": "session_meta",
                "payload": {"id": id, "cwd": "/repo", "source": "cli"}
            })
            .to_string(),
        )
        .unwrap();
        id
    }

    /// Both the direct terminal and the pane host build their arguments here,
    /// from the environment of the launch.
    #[test]
    fn codex_resumes_only_a_conversation_of_the_home_it_is_launched_with() {
        crate::project::test_support::with_isolated_config(|| {
            let default_home = dirs::home_dir().unwrap().join(".codex");
            let instance = tempfile::tempdir().unwrap();
            let on_default = record_codex_session(&default_home);
            let on_instance = record_codex_session(instance.path());
            let instance_env = [(
                "CODEX_HOME".to_string(),
                instance.path().display().to_string(),
            )];
            let args = |id, env: &[(String, String)]| {
                terminal_args_for(&Provider::Codex, id, true, None, None, env)
            };
            let resumes = |id: Uuid| {
                vec![
                    "resume".to_string(),
                    id.to_string(),
                    "--dangerously-bypass-approvals-and-sandbox".to_string(),
                ]
            };
            // Codex's own list of its home's conversations.
            let picker = vec![
                "resume".to_string(),
                "--dangerously-bypass-approvals-and-sandbox".to_string(),
            ];

            assert_eq!(args(on_default, &[]), resumes(on_default));
            assert_eq!(args(on_instance, &[]), picker);
            assert_eq!(args(on_instance, &instance_env), resumes(on_instance));
            assert_eq!(args(on_default, &instance_env), picker);
        });
    }

    #[cfg(target_os = "linux")]
    struct CountedOut(Arc<AtomicBool>);

    #[cfg(target_os = "linux")]
    impl Drop for CountedOut {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    /// A terminal on an instance running `script`, and whether it was counted
    /// out.
    #[cfg(target_os = "linux")]
    fn on_an_instance(
        dir: &std::path::Path,
        script: &str,
    ) -> (
        TerminalHandle,
        Arc<AtomicBool>,
        tokio_mpsc::Receiver<CliToServer>,
    ) {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("stand-in");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        let counted_out = Arc::new(AtomicBool::new(false));
        let tab = CodexInstanceTab::new(
            "0123456789ab",
            "A",
            Box::new(CountedOut(counted_out.clone())),
        );
        let (tx, rx) = tokio_mpsc::channel(64);
        let handle = TerminalHandle::spawn(
            7,
            Uuid::new_v4(),
            Uuid::new_v4(),
            &Provider::Codex,
            &path.display().to_string(),
            &dir.display().to_string(),
            &[],
            false,
            None,
            Some(tab),
            tx,
        )
        .unwrap();
        (handle, counted_out, rx)
    }

    #[cfg(target_os = "linux")]
    fn within(limit: std::time::Duration, done: impl Fn() -> bool) -> bool {
        let started = std::time::Instant::now();
        while !done() {
            if started.elapsed() > limit {
                return false;
            }
            thread::sleep(std::time::Duration::from_millis(20));
        }
        true
    }

    #[cfg(target_os = "linux")]
    fn written_pid(path: &std::path::Path) -> i32 {
        let read = || std::fs::read_to_string(path).ok()?.trim().parse().ok();
        assert!(within(std::time::Duration::from_secs(20), || read().is_some()));
        read().unwrap()
    }

    /// Killing a terminal returns before all of its Codex is gone, here because
    /// one part ignores the hang-up and an app-server leads its own process
    /// group. Either could write a refreshed login back after a sign-out, so
    /// the tab counts until both are gone, and both are made to go.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_tab_on_an_instance_counts_until_its_last_codex_process_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("app-server"),
            "trap '' HUP TERM\necho $$ > server\nwhile :; do sleep 0.1; done\n",
        )
        .unwrap();
        let (handle, counted_out, _rx) = on_an_instance(
            dir.path(),
            "#!/bin/bash\n\
             (trap '' HUP TERM; echo $BASHPID > member; while :; do sleep 0.1; done) &\n\
             (exec setsid bash -c 'exec -a codex sh app-server') &\n\
             wait\n",
        );
        let member = written_pid(&dir.path().join("member"));
        let server = written_pid(&dir.path().join("server"));
        let group = handle.process_group_id().unwrap();
        assert_eq!(unsafe { libc::getpgid(member) }, group);
        assert_ne!(unsafe { libc::getpgid(server) }, group);

        handle.shutdown();
        assert!(
            !counted_out.load(Ordering::SeqCst),
            "two of its processes still run"
        );
        // A sign-out waits 15 seconds.
        assert!(within(std::time::Duration::from_secs(12), || {
            counted_out.load(Ordering::SeqCst)
        }));
        for pid in [member, server] {
            assert!(
                Process::of(pid).is_none_or(|process| !process.running()),
                "{pid} outlived the lease"
            );
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn a_tab_on_an_instance_is_counted_out_when_its_codex_exits_by_itself() {
        let dir = tempfile::tempdir().unwrap();
        let (handle, counted_out, _rx) = on_an_instance(dir.path(), "#!/bin/sh\nread line\n");
        thread::sleep(std::time::Duration::from_millis(200));
        assert!(!counted_out.load(Ordering::SeqCst), "it runs");
        assert_eq!(
            handle.lifecycle.lock().unwrap().0,
            TerminalLifecycle::Running
        );
        handle.write_bytes(b"\n").unwrap();
        // The handle stays, as it does in the project's list of terminals.
        assert!(within(std::time::Duration::from_secs(10), || {
            counted_out.load(Ordering::SeqCst)
        }));
        drop(handle);
    }

    /// An adopted process that turns out to have exited is followed by a fresh
    /// launch of the same tab.
    #[test]
    #[cfg(target_os = "linux")]
    fn one_ended_attempt_at_a_terminal_does_not_count_out_the_next() {
        let counted_out = Arc::new(AtomicBool::new(false));
        let tab = CodexInstanceTab::new(
            "0123456789ab",
            "A",
            Box::new(CountedOut(counted_out.clone())),
        );
        let (ended, next) = (tab.for_terminal(), tab.for_terminal());
        drop(tab);
        ended.leave(None).unwrap().ended();
        assert!(ended.leave(None).is_none(), "once per terminal");
        assert!(!counted_out.load(Ordering::SeqCst));
        next.leave(None).unwrap().ended();
        assert!(counted_out.load(Ordering::SeqCst));
    }

    /// A terminal on an instance, attached to a pane host that is no more than
    /// a socket: it says that its provider leads `group`, and notes what it is
    /// told.
    #[cfg(target_os = "linux")]
    #[allow(clippy::type_complexity)]
    fn on_a_host_saying(
        lifecycle: TerminalLifecycle,
        group: i32,
    ) -> (
        HostedTerminalHandle,
        Arc<AtomicBool>,
        thread::JoinHandle<Vec<crate::pane_host::ControllerToHost>>,
    ) {
        use crate::pane_host::{self, HostToController};
        let runtime = tempfile::tempdir().unwrap();
        let (stream, mut host) = UnixStream::pair().unwrap();
        let descriptor = pane_host::RuntimeDescriptor {
            protocol_version: pane_host::HOST_PROTOCOL_VERSION,
            project_id: Uuid::new_v4(),
            pane_id: 7,
            runtime_id: Uuid::new_v4(),
            instance_id: Uuid::new_v4(),
            owner_uid: unsafe { libc::getuid() },
            controller_generation: 1,
            controller_id: None,
            session_name: "ph_7_no_such_session".to_string(),
            socket_path: runtime.path().join("c.sock"),
            credential_path: runtime.path().join("credential"),
            created_at_unix_ms: 0,
            codex_instance: None,
        };
        pane_host::write_frame(
            &mut host,
            &HostToController::Adopted {
                protocol_version: pane_host::HOST_PROTOCOL_VERSION,
                runtime_id: descriptor.runtime_id,
                instance_id: descriptor.instance_id,
                provider_pid: u32::try_from(group).ok(),
                process_group_id: Some(group),
                lifecycle,
                status: None,
                oldest_seq: 0,
                current_seq: 0,
                truncated: false,
                controller_generation: 1,
            },
        )
        .unwrap();
        let told = thread::spawn(move || {
            std::iter::from_fn(|| pane_host::read_frame(&mut host).ok())
                .take(1)
                .collect()
        });
        let counted_out = Arc::new(AtomicBool::new(false));
        let tab = CodexInstanceTab::new(
            "0123456789ab",
            "A",
            Box::new(CountedOut(counted_out.clone())),
        );
        let (tx, _rx) = tokio_mpsc::channel(64);
        let project = descriptor.project_id;
        let handle =
            HostedTerminalHandle::finish_attach(stream, descriptor, project, Some(tab), tx, true)
                .unwrap();
        (handle, counted_out, told)
    }

    #[cfg(target_os = "linux")]
    fn in_a_runtime_dir_of_its_own(run: impl FnOnce()) {
        let _env = crate::project::test_support::env_lock();
        let root = tempfile::tempdir().unwrap();
        let before = std::env::var_os("XDG_RUNTIME_DIR");
        std::env::set_var("XDG_RUNTIME_DIR", root.path());
        run();
        match before {
            Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }
    }

    /// The number of a provider that exited days ago can belong to another
    /// tab's agent by now, app-server included. So can a number whose process
    /// the pane host did not start, whatever the host says.
    #[test]
    #[cfg(target_os = "linux")]
    fn ending_a_terminal_never_ends_a_process_group_it_did_not_start() {
        use provider_group::tests::Bystander;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("app-server"),
            "echo $$ > server\nwhile :; do sleep 0.1; done\n",
        )
        .unwrap();
        let agent = Bystander::started_here(&format!(
            "cd '{}'; (exec setsid bash -c 'exec -a codex sh app-server') & wait",
            dir.path().display()
        ));
        let server = Process::of(written_pid(&dir.path().join("server"))).unwrap();
        let elsewhere = Bystander::started_by_another();

        let (exited, exited_counted_out, exited_told) =
            on_a_host_saying(TerminalLifecycle::Exited, agent.pid());
        let (running, running_counted_out, running_told) =
            on_a_host_saying(TerminalLifecycle::Running, elsewhere.pid());
        in_a_runtime_dir_of_its_own(|| {
            exited.shutdown();
            running.shutdown();
        });

        // Longer than the grace before the last signal, and a sign-out waits
        // 15 seconds.
        let counted_out = within(std::time::Duration::from_secs(13), || {
            exited_counted_out.load(Ordering::SeqCst) && running_counted_out.load(Ordering::SeqCst)
        });
        let untouched = agent.runs() && server.running() && elsewhere.runs();
        server.signal(libc::SIGKILL);
        assert!(untouched, "somebody else's agent was ended");
        assert!(counted_out, "the tab still counts");
        use crate::pane_host::ControllerToHost::{EndExited, Shutdown};
        // An older host signals the number itself on `Shutdown`.
        assert!(matches!(exited_told.join().unwrap()[..], [EndExited]));
        assert!(matches!(running_told.join().unwrap()[..], [Shutdown]));
    }

    /// The pane host is killed before it has ended a provider that ignores the
    /// first signals.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_provider_that_outlives_its_pane_host_is_ended() {
        use provider_group::tests::Bystander;
        let provider = Bystander::started_here("trap '' HUP TERM; while :; do sleep 0.1; done");
        let (handle, counted_out, _told) =
            on_a_host_saying(TerminalLifecycle::Running, provider.pid());
        in_a_runtime_dir_of_its_own(|| handle.shutdown());
        assert!(!counted_out.load(Ordering::SeqCst), "it still runs");
        assert!(within(std::time::Duration::from_secs(12), || {
            counted_out.load(Ordering::SeqCst)
        }));
        assert!(!provider.runs(), "it outlived the lease");
    }

    /// A daemon reboot: the pane host keeps the process, and the next daemon
    /// adopts it. The tab counts on its instance again, and ending it ends the
    /// process first.
    #[test]
    #[cfg(target_os = "linux")]
    fn an_adopted_terminal_counts_on_its_instance_until_its_codex_is_gone() {
        use crate::pane_host::{self, ControllerToHost, HostToController};
        use std::os::unix::fs::PermissionsExt;
        let tmux = |args: &[&str]| {
            std::process::Command::new("tmux")
                .args(args)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        };
        if !tmux(&["-V"]) {
            return; // no pane hosts here either
        }
        let _env = crate::project::test_support::env_lock();
        let root = tempfile::tempdir().unwrap();
        let previous_runtime = std::env::var_os("XDG_RUNTIME_DIR");
        std::env::set_var("XDG_RUNTIME_DIR", root.path());

        let (project, pane_id, id) = (Uuid::new_v4(), 7, "0123456789ab");
        let login = |sign_in| {
            Some(pane_host::CodexLogin {
                instance: id,
                sign_in,
            })
        };
        let runtime_id = Uuid::new_v4();
        let paths = pane_host::runtime_paths(project, pane_id, runtime_id).unwrap();
        let descriptor = pane_host::RuntimeDescriptor {
            protocol_version: pane_host::HOST_PROTOCOL_VERSION,
            project_id: project,
            pane_id,
            runtime_id,
            instance_id: Uuid::new_v4(),
            owner_uid: unsafe { libc::getuid() },
            controller_generation: 1,
            controller_id: None,
            session_name: pane_host::host_session_name(pane_id, runtime_id, login("A")),
            socket_path: paths.socket.clone(),
            credential_path: paths.credential.clone(),
            created_at_unix_ms: 0,
            codex_instance: None,
        };
        pane_host::write_private(&paths.credential, b"test-credential").unwrap();
        pane_host::write_descriptor(&paths.descriptor, &descriptor).unwrap();
        // The host runs in this process. Its tmux session, on a server of this
        // project's own, only says that it is alive.
        let server = format!("apas-{project}");
        assert!(tmux(&[
            "-L",
            &server,
            "new-session",
            "-d",
            "-s",
            &descriptor.session_name,
            "sleep 120",
        ]));
        let host_dir = paths.dir.clone();
        let host = thread::spawn(move || pane_host::run_host(host_dir));
        let codex = root.path().join("codex");
        std::fs::write(
            &codex,
            "#!/bin/sh\ntrap '' HUP\nwhile :; do sleep 0.1; done\n",
        )
        .unwrap();
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut stream =
            pane_host::connect_with_retry(&paths.socket, std::time::Duration::from_secs(10))
                .unwrap();
        pane_host::write_frame(
            &mut stream,
            &ControllerToHost::Create {
                protocol_version: pane_host::HOST_PROTOCOL_VERSION,
                credential: "test-credential".to_string(),
                project_id: project,
                pane_id,
                runtime_id,
                controller_id: Uuid::new_v4(),
                controller_generation: 1,
                provider: Provider::Codex,
                binary_path: codex.display().to_string(),
                cwd: root.path().display().to_string(),
                env: Vec::new(),
                conversation_id: Uuid::new_v4(),
                resume: false,
                initial_prompt: None,
            },
        )
        .unwrap();
        let HostToController::Adopted {
            process_group_id, ..
        } = pane_host::read_frame(&mut stream).unwrap()
        else {
            panic!("the host did not start it");
        };
        pane_host::write_frame(&mut stream, &ControllerToHost::Detach { reboot: true }).unwrap();
        drop(stream);

        let counted_out = Arc::new(AtomicBool::new(false));
        let tab = CodexInstanceTab::new(id, "A", Box::new(CountedOut(counted_out.clone())));
        let (tx, _rx) = tokio_mpsc::channel(64);
        let handle = HostedTerminalHandle::adopt_existing(pane_id, project, Some(tab), tx)
            .unwrap()
            .expect("it is still running");
        assert_eq!(handle.process_group_id(), process_group_id);
        let handle = TerminalRuntimeHandle::Hosted(handle);
        assert_eq!(handle.codex_instance(), Some(id));
        assert!(!counted_out.load(Ordering::SeqCst));

        // The same machine a moment later, with a host on this instance and a
        // tab on the Default login, the other way round, and with a host from
        // before someone else signed in to the instance: never adopted.
        let mut refused = Vec::new();
        for (pane_id, running, wanted) in [
            (8, login("A"), None),
            (9, None, Some("A")),
            (10, login("A"), Some("B")),
        ] {
            let runtime_id = Uuid::new_v4();
            let paths = pane_host::runtime_paths(project, pane_id, runtime_id).unwrap();
            let other = pane_host::RuntimeDescriptor {
                pane_id,
                runtime_id,
                session_name: pane_host::host_session_name(pane_id, runtime_id, running),
                socket_path: paths.socket.clone(),
                credential_path: paths.credential.clone(),
                ..descriptor.clone()
            };
            pane_host::write_private(&paths.credential, b"test-credential").unwrap();
            pane_host::write_descriptor(&paths.descriptor, &other).unwrap();
            assert!(tmux(&[
                "-L",
                &server,
                "new-session",
                "-d",
                "-s",
                &other.session_name,
                "sleep 120",
            ]));
            let tab = wanted.map(|sign_in| CodexInstanceTab::new(id, sign_in, Box::new(())));
            let (tx, _rx) = tokio_mpsc::channel(64);
            let adopted = HostedTerminalHandle::adopt_existing(pane_id, project, tab, tx);
            refused.push(
                adopted.is_ok_and(|handle| handle.is_none())
                    && !pane_host::runtime_is_live(&other)
                    && !paths.descriptor.exists(),
            );
        }

        let codex = Process::of(process_group_id.unwrap()).unwrap();
        handle.shutdown();
        let ended = within(std::time::Duration::from_secs(12), || {
            counted_out.load(Ordering::SeqCst)
        });
        let running = codex.running();
        let _ = tmux(&["-L", &server, "kill-server"]);
        let _ = host.join();
        match previous_runtime {
            Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }
        assert!(ended, "a sign-out waits 15 seconds");
        assert!(!running, "its Codex outlived the lease");
        assert_eq!(refused, [true; 3], "a host on another login was kept");
    }

    /// Autopilot reports a pause on a tab's behalf only when its agent ended
    /// by itself. A close, a provider reboot and a project stop end it too,
    /// and those must read as asked for.
    #[test]
    fn an_exit_this_cli_asked_for_is_told_apart_from_a_provider_ending_by_itself() {
        let _env = crate::project::test_support::env_lock();
        let runtime = tempfile::tempdir().unwrap();
        let previous_runtime = std::env::var_os("XDG_RUNTIME_DIR");
        std::env::set_var("XDG_RUNTIME_DIR", runtime.path());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (tx, mut rx) = tokio_mpsc::channel(64);
            let spawn = |binary: &str| {
                TerminalRuntimeHandle::Direct(
                    TerminalHandle::spawn(
                        1,
                        Uuid::new_v4(),
                        Uuid::new_v4(),
                        &Provider::Claude,
                        binary,
                        "/tmp",
                        &[],
                        false,
                        None,
                        None,
                        tx.clone(),
                    )
                    .expect("spawn pty"),
                )
            };

            let ended = spawn("/bin/true");
            tokio::time::timeout(std::time::Duration::from_secs(10), async {
                while ended.lifecycle() != TerminalLifecycle::Exited {
                    rx.recv().await.expect("the pty reader reports the exit");
                }
            })
            .await
            .expect("the provider never exited");
            assert!(!ended.shutdown_requested());

            let closed = spawn("/bin/cat");
            assert!(!closed.shutdown_requested());
            closed.shutdown();
            assert!(closed.shutdown_requested());
        });

        match previous_runtime {
            Some(value) => std::env::set_var("XDG_RUNTIME_DIR", value),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }
    }

    #[test]
    fn terminal_instance_identity_is_stable_and_unique_per_spawn() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (tx, _rx) = tokio_mpsc::channel(64);
            let session_id = Uuid::new_v4();
            let first = TerminalHandle::spawn(
                1,
                session_id,
                Uuid::new_v4(),
                &Provider::Claude,
                "/bin/cat",
                "/tmp",
                &[],
                false,
                None,
                None,
                tx.clone(),
            )
            .expect("spawn first pty");
            let second = TerminalHandle::spawn(
                1,
                session_id,
                Uuid::new_v4(),
                &Provider::Claude,
                "/bin/cat",
                "/tmp",
                &[],
                false,
                None,
                None,
                tx,
            )
            .expect("spawn replacement pty");

            let first_id = first.instance_id();
            assert_eq!(first.instance_id(), first_id);
            assert_ne!(first_id, second.instance_id());
            first.shutdown();
            second.shutdown();
        });
    }

    /// Detaching a host for a reboot does not protect it from a later
    /// `shutdown()`.
    ///
    /// `detach_for_reboot` only asks the host to release its controller so the
    /// replacement can adopt it; it deliberately does not mark the handle
    /// shutting-down, because the handle is still the live controller until
    /// the process is replaced. The consequence is sharp: anything that walks
    /// the pane map calling `shutdown()` afterwards runs `terminate_tmux_host`,
    /// killing the session and deleting the runtime directory, so adoption
    /// after the exec finds nothing and silently starts fresh providers while
    /// still reporting the panes as live-adopted.
    ///
    /// That is why project teardown skips terminal cleanup when a reboot was
    /// requested. This test fails if detaching ever starts implying shutdown,
    /// which would make that guard look redundant and invite its removal.
    #[cfg(unix)]
    #[test]
    fn detaching_for_reboot_leaves_the_handle_live() {
        let root = tempfile::tempdir().unwrap();
        let (controller, _peer) = UnixStream::pair().unwrap();
        let session_id = Uuid::new_v4();
        let instance_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        let handle = HostedTerminalHandle {
            pane_id: 920,
            instance_id,
            group: None,
            descriptor: crate::pane_host::RuntimeDescriptor {
                protocol_version: crate::pane_host::HOST_PROTOCOL_VERSION,
                project_id: session_id,
                pane_id: 920,
                runtime_id,
                instance_id,
                owner_uid: unsafe { libc::getuid() },
                controller_generation: 1,
                controller_id: Some(Uuid::new_v4()),
                session_name: "ph_920_reboot".to_string(),
                socket_path: root.path().join("c.sock"),
                credential_path: root.path().join("credential"),
                created_at_unix_ms: 1,
                codex_instance: None,
            },
            stream: Arc::new(Mutex::new(controller)),
            lifecycle: Arc::new(Mutex::new((TerminalLifecycle::Running, None))),
            runtime: Arc::new(Mutex::new(shared::TerminalRuntimeReconciliation {
                runtime_id: Some(runtime_id),
                ..Default::default()
            })),
            shutting_down: Arc::new(AtomicBool::new(false)),
            codex_instance: None,
            host_probe: Arc::new(|_| true),
        };

        handle
            .detach_for_reboot()
            .expect("detach is written to the host");

        assert!(
            !handle.shutting_down.load(Ordering::SeqCst),
            "detaching must leave the handle live, so a reboot's teardown has \
             to skip terminal cleanup rather than rely on this flag"
        );
    }

    #[cfg(unix)]
    #[test]
    fn hosted_controller_loss_with_a_dead_host_is_reported_as_exited() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let root = tempfile::tempdir().unwrap();
            let (controller, peer) = UnixStream::pair().unwrap();
            let reader = controller.try_clone().unwrap();
            let session_id = Uuid::new_v4();
            let instance_id = Uuid::new_v4();
            let runtime_id = Uuid::new_v4();
            let descriptor = crate::pane_host::RuntimeDescriptor {
                protocol_version: crate::pane_host::HOST_PROTOCOL_VERSION,
                project_id: session_id,
                pane_id: 920,
                runtime_id,
                instance_id,
                owner_uid: unsafe { libc::getuid() },
                controller_generation: 1,
                controller_id: Some(Uuid::new_v4()),
                session_name: "ph_920_dead".to_string(),
                socket_path: root.path().join("c.sock"),
                credential_path: root.path().join("credential"),
                created_at_unix_ms: 1,
                codex_instance: None,
            };
            let lifecycle = Arc::new(Mutex::new((TerminalLifecycle::Running, None)));
            let handle = HostedTerminalHandle {
                pane_id: 920,
                instance_id,
                group: None,
                descriptor,
                stream: Arc::new(Mutex::new(controller)),
                lifecycle: lifecycle.clone(),
                runtime: Arc::new(Mutex::new(shared::TerminalRuntimeReconciliation {
                    runtime_id: Some(runtime_id),
                    ..Default::default()
                })),
                shutting_down: Arc::new(AtomicBool::new(false)),
                // Supervision says the host's tmux session no longer exists.
                codex_instance: None,
                host_probe: Arc::new(|_| false),
            };
            let (tx, mut rx) = tokio_mpsc::channel(4);
            handle.start_reader(session_id, reader, tx);
            drop(peer);

            let mut exited_state = None;
            let mut exited_event = None;
            for _ in 0..3 {
                let message = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                    .await
                    .expect("hosted reader did not report the dead host")
                    .expect("terminal state channel closed");
                match message {
                    CliToServer::TerminalState {
                        lifecycle: TerminalLifecycle::Exited,
                        status,
                        ..
                    } => exited_state = status,
                    CliToServer::TerminalExited {
                        pane_id, status, ..
                    } => exited_event = Some((pane_id, status)),
                    _ => {}
                }
            }

            let status = exited_state.expect("dead host was not reported as exited");
            assert!(
                status.contains("ph_920_dead"),
                "status names the tmux session: {status}"
            );
            assert!(
                status.contains("reboot the pane"),
                "status says what to do: {status}"
            );
            let (pane_id, event_status) =
                exited_event.expect("no TerminalExited for the dead host");
            assert_eq!(pane_id, 920);
            assert_eq!(event_status.as_deref(), Some(status.as_str()));
            assert!(lifecycle
                .lock()
                .is_ok_and(|state| state.0 == TerminalLifecycle::Exited));
            assert!(matches!(
                handle.state_message(session_id),
                CliToServer::TerminalState {
                    lifecycle: TerminalLifecycle::Exited,
                    ..
                }
            ));
        });
    }

    #[cfg(unix)]
    #[test]
    fn hosted_controller_disconnect_is_retained_and_reported() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let root = tempfile::tempdir().unwrap();
            let (controller, peer) = UnixStream::pair().unwrap();
            let reader = controller.try_clone().unwrap();
            let session_id = Uuid::new_v4();
            let instance_id = Uuid::new_v4();
            let runtime_id = Uuid::new_v4();
            let descriptor = crate::pane_host::RuntimeDescriptor {
                protocol_version: crate::pane_host::HOST_PROTOCOL_VERSION,
                project_id: session_id,
                pane_id: 41,
                runtime_id,
                instance_id,
                owner_uid: unsafe { libc::getuid() },
                controller_generation: 1,
                controller_id: Some(Uuid::new_v4()),
                session_name: "missing-test-host".to_string(),
                socket_path: root.path().join("c.sock"),
                credential_path: root.path().join("credential"),
                created_at_unix_ms: 1,
                codex_instance: None,
            };
            let lifecycle = Arc::new(Mutex::new((TerminalLifecycle::Running, None)));
            let handle = HostedTerminalHandle {
                pane_id: 41,
                instance_id,
                group: None,
                descriptor,
                stream: Arc::new(Mutex::new(controller)),
                lifecycle: lifecycle.clone(),
                runtime: Arc::new(Mutex::new(shared::TerminalRuntimeReconciliation {
                    runtime_id: Some(runtime_id),
                    ..Default::default()
                })),
                shutting_down: Arc::new(AtomicBool::new(false)),
                codex_instance: None,
                host_probe: Arc::new(|_| true),
            };
            let (tx, mut rx) = tokio_mpsc::channel(4);
            handle.start_reader(session_id, reader, tx);
            drop(peer);

            let mut disconnected = None;
            for _ in 0..2 {
                let message = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
                    .await
                    .expect("hosted reader did not report disconnect")
                    .expect("terminal state channel closed");
                if let CliToServer::TerminalState {
                    pane_id,
                    instance_id: reported_instance,
                    lifecycle: TerminalLifecycle::Disconnected,
                    status,
                    runtime,
                    ..
                } = message
                {
                    disconnected = Some((pane_id, reported_instance, status, runtime));
                }
            }

            let (pane_id, reported_instance, status, runtime) =
                disconnected.expect("disconnect remained indistinguishable from idle");
            assert_eq!(pane_id, 41);
            assert_eq!(reported_instance, Some(instance_id));
            assert!(status
                .as_deref()
                .is_some_and(|status| status.contains("controller disconnected")));
            assert_eq!(
                runtime.and_then(|runtime| runtime.runtime_id),
                Some(runtime_id)
            );
            assert!(lifecycle
                .lock()
                .is_ok_and(|state| state.0 == TerminalLifecycle::Disconnected));
            assert!(matches!(
                handle.state_message(session_id),
                CliToServer::TerminalState {
                    lifecycle: TerminalLifecycle::Disconnected,
                    ..
                }
            ));
        });
    }

    #[test]
    fn resize_is_idempotent_and_clamps_zero() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (tx, _rx) = tokio_mpsc::channel(64);
            let handle = TerminalHandle::spawn(
                1,
                Uuid::new_v4(),
                Uuid::new_v4(),
                &Provider::Claude,
                "/bin/cat",
                "/tmp",
                &[],
                false,
                None,
                None,
                tx,
            )
            .expect("spawn pty");

            handle.resize(120, 40).expect("first resize");
            // Same size again: must be accepted without re-issuing TIOCSWINSZ.
            handle.resize(120, 40).expect("redundant resize");
            // A 0-dimension viewport (hidden tab, pre-layout) must not
            // reach the pty — some TUIs divide by the row count.
            handle.resize(0, 0).expect("zero resize clamps");

            handle.shutdown();
        });
    }
}
