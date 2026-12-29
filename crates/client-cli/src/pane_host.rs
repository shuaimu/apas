//! Persistent one-pane terminal host and controller transport.
//!
//! The host owns the provider PTY outside the replaceable project CLI.  Only
//! non-secret identity is persisted; a random credential lives in a separate
//! mode-0600 host-local file and raw terminal bytes remain in memory.

use anyhow::{bail, Context, Result};
use portable_pty::{native_pty_system, MasterPty, PtySize};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use sha2::{Digest, Sha256};
use shared::{Provider, TerminalLifecycle};
use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

use crate::terminal_pane::provider_group::{self, ProviderGroup};

pub const HOST_PROTOCOL_VERSION: u32 = 1;
const MAX_FRAME_BYTES: usize = 1024 * 1024;
/// Where a pane-host keeps its own log, relative to the APAS runtime
/// directory. A host's stderr is the tmux pane it runs in, which vanishes with
/// the process, and its runtime directory is removed when it exits cleanly —
/// so a host that died had nowhere to leave a trace. This directory is
/// host-local and volatile like the runtime root, and outlives the host.
const HOST_LOG_DIR: &str = "pane-host-logs";
const HOST_LOG_ROTATE_BYTES: u64 = 1024 * 1024;
const HOST_LOG_RETAIN: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const HOST_LOCAL_BIN_RETAIN: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const OUTPUT_RING_MAX_BYTES: usize = 512 * 1024;
const DEFAULT_COLS: u16 = 80;
const DEFAULT_ROWS: u16 = 24;
const READ_CHUNK_BYTES: usize = 8 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeDescriptor {
    pub protocol_version: u32,
    pub project_id: Uuid,
    pub pane_id: u32,
    pub runtime_id: Uuid,
    pub instance_id: Uuid,
    pub owner_uid: u32,
    pub controller_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub controller_id: Option<Uuid>,
    pub session_name: String,
    pub socket_path: PathBuf,
    pub credential_path: PathBuf,
    pub created_at_unix_ms: u64,
    /// The Codex instance whose login this host's process runs on. `None` on
    /// the Default login and for every other provider. Read from the session
    /// name, see [`host_session_name`].
    #[serde(skip)]
    pub codex_instance: Option<String>,
}

/// The login of a Codex instance that a process was started on.
#[derive(Clone, Copy)]
pub struct CodexLogin<'a> {
    pub instance: &'a str,
    /// `TabLease::sign_in`: another text after every sign-in.
    pub sign_in: &'a str,
}

/// The name of a host's tmux session. It also says which Codex login the
/// host's process runs on, so that a tab adopts only a process on its own.
///
/// It is in the name because a host rewrites `runtime.json` each time it is
/// adopted, and one that runs an older APAS would drop a field it does not
/// know. The name comes back unchanged from all of them. A host on the Default
/// login, or with another provider, has the name it always had.
///
/// The name is shown and logged, so it holds only a digest of the sign-in.
pub(crate) fn host_session_name(
    pane_id: u32,
    runtime_id: Uuid,
    login: Option<CodexLogin<'_>>,
) -> String {
    let login = login.map(login_suffix).unwrap_or_default();
    format!("{}{login}", host_session_base(pane_id, runtime_id))
}

fn host_session_base(pane_id: u32, runtime_id: Uuid) -> String {
    format!("ph_{pane_id}_{}", &runtime_id.simple().to_string()[..8])
}

const LOGIN_SUFFIX: &str = "_codex_";

fn login_suffix(login: CodexLogin<'_>) -> String {
    let sign_in: String = Sha256::digest(login.sign_in.as_bytes())[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{LOGIN_SUFFIX}{}_{sign_in}", sanitize(login.instance))
}

impl RuntimeDescriptor {
    /// What the session name says about the login. Empty for the Default one.
    fn login_suffix(&self) -> &str {
        self.session_name
            .strip_prefix(&host_session_base(self.pane_id, self.runtime_id))
            .unwrap_or_default()
    }

    fn runs_on(&self, login: Option<CodexLogin<'_>>) -> bool {
        self.login_suffix() == login.map(login_suffix).unwrap_or_default()
    }

    fn named_codex_instance(&self) -> Option<String> {
        let login = self.login_suffix().strip_prefix(LOGIN_SUFFIX)?;
        let (instance, _sign_in) = login.rsplit_once('_')?;
        Some(instance.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct OutputChunk {
    pub seq: u64,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControllerToHost {
    Create {
        protocol_version: u32,
        credential: String,
        project_id: Uuid,
        pane_id: u32,
        runtime_id: Uuid,
        controller_id: Uuid,
        controller_generation: u64,
        provider: Provider,
        binary_path: String,
        cwd: String,
        env: Vec<(String, String)>,
        conversation_id: Uuid,
        resume: bool,
        initial_prompt: Option<String>,
    },
    Adopt {
        protocol_version: u32,
        credential: String,
        project_id: Uuid,
        pane_id: u32,
        runtime_id: Uuid,
        controller_id: Uuid,
        controller_generation: u64,
        acknowledged_seq: Option<u64>,
    },
    Input {
        data: Vec<u8>,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
    Ack {
        seq: u64,
    },
    Detach {
        reboot: bool,
    },
    Shutdown,
    /// The same for a provider that has exited: end what it left behind. A
    /// host from an older APAS signals the process group's number on
    /// `Shutdown` without asking whose it is by now. It cannot read this one
    /// and lets go of the controller, and its session is killed either way.
    EndExited,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostToController {
    Adopted {
        protocol_version: u32,
        runtime_id: Uuid,
        instance_id: Uuid,
        provider_pid: Option<u32>,
        process_group_id: Option<i32>,
        lifecycle: TerminalLifecycle,
        status: Option<String>,
        oldest_seq: u64,
        current_seq: u64,
        truncated: bool,
        controller_generation: u64,
    },
    Output {
        seq: u64,
        data: Vec<u8>,
    },
    State {
        lifecycle: TerminalLifecycle,
        status: Option<String>,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RebootHandoffMarker {
    pub protocol_version: u32,
    pub request_id: Uuid,
    pub project_id: Uuid,
    pub expected_executable: PathBuf,
    pub expected_version: String,
    pub controller_generation: u64,
    pub runtime_ids: Vec<Uuid>,
    pub deadline_unix_ms: u64,
}

#[derive(Debug, Clone)]
pub struct RuntimePaths {
    pub dir: PathBuf,
    pub descriptor: PathBuf,
    pub credential: PathBuf,
    pub socket: PathBuf,
}

pub(crate) fn short_uuid(id: Uuid) -> String {
    id.simple().to_string()[..12].to_string()
}

pub fn runtime_root() -> Result<PathBuf> {
    let root = crate::config::Config::runtime_dir()?.join("ph");
    ensure_private_dir(&root)?;
    Ok(root)
}

pub fn project_runtime_root(project_id: Uuid) -> Result<PathBuf> {
    let root = runtime_root()?.join(short_uuid(project_id));
    ensure_private_dir(&root)?;
    Ok(root)
}

fn project_tombstone(project_id: Uuid) -> Result<PathBuf> {
    Ok(project_runtime_root(project_id)?.join("tombstone"))
}

pub fn handoff_marker_path(project_id: Uuid) -> Result<PathBuf> {
    Ok(project_runtime_root(project_id)?.join("handoff.json"))
}

pub fn tombstone_project_hosts(project_id: Uuid) -> Result<()> {
    write_private(&project_tombstone(project_id)?, b"cleanup-in-progress")
}

pub fn clear_project_host_tombstone(project_id: Uuid) {
    if let Ok(path) = project_tombstone(project_id) {
        let _ = fs::remove_file(path);
    }
    prune_project_runtime_root(project_id);
}

/// Remove a project's runtime directory once nothing is left in it.
///
/// Pane cleanup only ever removed the per-pane directory, so every project that
/// had hosted a pane left an empty skeleton under the runtime root forever. They
/// cost almost nothing individually — this is a tmpfs and the directories are
/// empty — but they accumulate without bound and they actively obscure real
/// state: an audit that lists project directories reads dozens of dead projects
/// alongside the live ones.
///
/// `remove_dir` rather than a check-then-delete: it refuses on a non-empty
/// directory, so a surviving pane, an in-progress `tombstone`, or a pending
/// `handoff.json` all keep the directory automatically, with no window between
/// deciding it is empty and removing it.
fn prune_project_runtime_root(project_id: Uuid) {
    if let Ok(root) = project_runtime_root(project_id) {
        let _ = fs::remove_dir(root);
    }
}

pub fn runtime_paths(project_id: Uuid, pane_id: u32, runtime_id: Uuid) -> Result<RuntimePaths> {
    let dir =
        project_runtime_root(project_id)?.join(format!("{pane_id}-{}", short_uuid(runtime_id)));
    let socket = dir.join("c.sock");
    check_socket_path(&socket)?;
    ensure_private_dir(&dir)?;
    Ok(RuntimePaths {
        descriptor: dir.join("runtime.json"),
        credential: dir.join("credential"),
        socket,
        dir,
    })
}

/// A Unix socket path must fit `sun_path`: 104 bytes on macOS, 108 on Linux,
/// including the terminating NUL. Too long, `bind` fails inside the host and
/// the controller only saw a handshake time out before falling back.
fn check_socket_path(socket: &Path) -> Result<()> {
    let limit = if cfg!(target_os = "linux") { 108 } else { 104 };
    let length = socket.as_os_str().len();
    if length >= limit {
        bail!(
            "pane-host socket path is {length} bytes, longer than this platform's {} byte limit: {}",
            limit - 1,
            socket.display()
        );
    }
    Ok(())
}

/// Log file for the host running `runtime_dir`, keyed the way the runtime
/// directory is (`<project>/<pane>-<runtime>`), so the log of a dead host can
/// be found from the descriptor the controller still holds.
pub fn host_log_path(runtime_dir: &Path) -> Result<PathBuf> {
    host_log_path_in(&crate::config::Config::runtime_dir()?, runtime_dir)
}

fn host_log_path_in(root: &Path, runtime_dir: &Path) -> Result<PathBuf> {
    let pane_dir = runtime_dir
        .file_name()
        .and_then(|name| name.to_str())
        .context("pane-host runtime directory has no name")?;
    let project_dir = runtime_dir
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        .context("pane-host runtime directory has no project parent")?;
    Ok(root
        .join(HOST_LOG_DIR)
        .join(sanitize(project_dir))
        .join(format!("{}.log", sanitize(pane_dir))))
}

/// Open the host's log for appending. Rotated once past
/// `HOST_LOG_ROTATE_BYTES`, and logs of hosts long gone are pruned so a busy
/// machine does not accumulate them forever. Bounded and best-effort: a host
/// must never fail to start because its log could not be opened.
pub fn open_host_log(runtime_dir: &Path) -> Result<File> {
    let path = host_log_path(runtime_dir)?;
    let dir = path.parent().context("pane-host log path has no parent")?;
    ensure_private_dir(dir)?;
    prune_stale_files(dir, None, HOST_LOG_RETAIN);
    if fs::metadata(&path).is_ok_and(|metadata| metadata.len() >= HOST_LOG_ROTATE_BYTES) {
        let _ = fs::rename(&path, path.with_extension("log.1"));
    }
    let mut options = OpenOptions::new();
    options.append(true).create(true).mode(0o600);
    let file = options.open(&path)?;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
    Ok(file)
}

/// Remove regular files in `dir` (other than `keep`) not modified within
/// `retain`. Used for old host logs and superseded executable copies; both are
/// safe to unlink while in use, because both live on local filesystems.
fn prune_stale_files(dir: &Path, keep: Option<&Path>, retain: Duration) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if keep == Some(path.as_path()) {
            continue;
        }
        let stale = entry
            .metadata()
            .ok()
            .filter(|metadata| metadata.is_file())
            .and_then(|metadata| metadata.modified().ok())
            .and_then(|modified| SystemTime::now().duration_since(modified).ok())
            .is_some_and(|age| age > retain);
        if stale {
            let _ = fs::remove_file(path);
        }
    }
}

static HOST_LOG_FD: AtomicI32 = AtomicI32::new(-1);

/// Make a host's death explain itself. A pane-host has no signal handling of
/// its own, so SIGHUP from tmux, a SIGTERM from a person, or a SIGBUS from an
/// executable that changed underneath it all ended the process with nothing
/// written anywhere. This writes one line naming the signal to the host log,
/// then restores the default disposition and re-raises, so the process still
/// dies exactly as it would have. Everything the handler does is
/// async-signal-safe: `write`, `signal`, `raise`. Panics are hooked here too,
/// through tracing, so they reach the same file.
pub fn install_host_diagnostics(log: &File) {
    use std::os::fd::AsRawFd;
    HOST_LOG_FD.store(log.as_raw_fd(), Ordering::SeqCst);
    for signal in [
        libc::SIGHUP,
        libc::SIGTERM,
        libc::SIGINT,
        libc::SIGBUS,
        libc::SIGSEGV,
        libc::SIGABRT,
        libc::SIGILL,
        libc::SIGFPE,
    ] {
        unsafe {
            let handler: extern "C" fn(libc::c_int) = fatal_signal_handler;
            libc::signal(signal, handler as usize as libc::sighandler_t);
        }
    }
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!(%info, "pane-host panicked");
        previous(info);
    }));
}

extern "C" fn fatal_signal_handler(signal: libc::c_int) {
    let message: &[u8] = match signal {
        libc::SIGHUP => b"pane-host: fatal signal SIGHUP (tmux session or controlling terminal went away)\n",
        libc::SIGTERM => b"pane-host: fatal signal SIGTERM\n",
        libc::SIGINT => b"pane-host: fatal signal SIGINT\n",
        libc::SIGBUS => b"pane-host: fatal signal SIGBUS (a mapped file such as the executable changed underneath the process)\n",
        libc::SIGSEGV => b"pane-host: fatal signal SIGSEGV\n",
        libc::SIGABRT => b"pane-host: fatal signal SIGABRT\n",
        libc::SIGILL => b"pane-host: fatal signal SIGILL\n",
        libc::SIGFPE => b"pane-host: fatal signal SIGFPE\n",
        _ => b"pane-host: fatal signal\n",
    };
    let fd = HOST_LOG_FD.load(Ordering::SeqCst);
    if fd >= 0 {
        unsafe {
            libc::write(fd, message.as_ptr() as *const libc::c_void, message.len());
        }
    }
    unsafe {
        libc::signal(signal, libc::SIG_DFL);
        libc::raise(signal);
    }
}

/// The executable a pane-host runs from.
///
/// The installed `apas` lives on a home directory this cluster shares over
/// NFS, and every install replaces it. A process on a local filesystem keeps
/// its unlinked executable alive for as long as it runs; a process whose
/// executable was unlinked on an NFS server has nothing to fault code pages
/// back in from, and dies with SIGBUS the first time memory pressure evicts
/// one. A pane-host sits idle for days, so it is the process most exposed to
/// that. It therefore runs from a host-local copy no later install touches.
/// Copies are keyed by content, so every host launched from one install shares
/// one copy, and superseded copies are pruned once nothing is likely to be
/// running from them. Any failure falls back to the shared path: a host that
/// launches from NFS is still better than one that does not launch.
pub fn host_local_executable(source: &Path) -> Result<PathBuf> {
    host_local_executable_in(&crate::host_storage::pane_host_bin_dir(), source)
}

fn host_local_executable_in(dir: &Path, source: &Path) -> Result<PathBuf> {
    let uid = unsafe { libc::getuid() };
    ensure_private_dir(dir)?;
    if fs::symlink_metadata(dir)?.file_type().is_symlink() {
        bail!("refusing symlinked executable directory {}", dir.display());
    }
    let bytes = fs::read(source).with_context(|| format!("read {}", source.display()))?;
    let target = dir.join(format!("apas-{}", content_fingerprint(&bytes)));
    if fs::symlink_metadata(&target).is_ok_and(|metadata| {
        metadata.is_file()
            && metadata.uid() == uid
            && metadata.len() == bytes.len() as u64
            && metadata.mode() & 0o100 != 0
    }) {
        return Ok(target);
    }
    // Write beside the target and rename into place, so a concurrent launch
    // never sees a half-written executable.
    let tmp = dir.join(format!(".apas-{}.partial", Uuid::new_v4().simple()));
    {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).mode(0o700);
        let mut file = options.open(&tmp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
    }
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o700))?;
    fs::rename(&tmp, &target)?;
    // Prove the copy runs here. `/var/tmp` mounted `noexec` would otherwise
    // make every host launch fail, which is worse than the hazard avoided.
    //
    // Retried, because this races with process creation anywhere else in the
    // daemon. Our write fd is `O_CLOEXEC`, but a `fork` in another thread
    // between the write and this exec leaves the child holding it until the
    // child execs — and a file open for writing cannot be executed, so the
    // kernel answers `ETXTBSY`. That window is microseconds and never
    // reproduced alone, only under a loaded process; a host that gave up here
    // would silently fall back to the NFS path this copy exists to avoid.
    let mut last_error = None;
    let mut runs = false;
    for attempt in 0..5 {
        if attempt > 0 {
            thread::sleep(Duration::from_millis(20 * attempt));
        }
        match Command::new(&target)
            .arg("--version")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
        {
            Ok(status) if status.success() => {
                runs = true;
                break;
            }
            // A non-zero exit is a real answer, not contention: this binary
            // does not run here, and retrying cannot change that.
            Ok(status) => {
                last_error = Some(format!("exited with {status}"));
                break;
            }
            Err(error) if error.kind() == ErrorKind::ExecutableFileBusy => {
                last_error = Some(error.to_string());
            }
            Err(error) => {
                last_error = Some(error.to_string());
                break;
            }
        }
    }
    if !runs {
        let _ = fs::remove_file(&target);
        bail!(
            "host-local executable copy {} does not run: {}",
            target.display(),
            last_error.unwrap_or_else(|| "unknown error".to_string())
        );
    }
    prune_stale_files(&dir, Some(&target), HOST_LOCAL_BIN_RETAIN);
    Ok(target)
}

/// Content identity for an executable copy. `DefaultHasher::new()` is keyed
/// with fixed constants, so the same bytes hash the same across processes and
/// daemon restarts, which is what lets copies be shared and pruned by name.
fn content_fingerprint(bytes: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("{:016x}-{}", hasher.finish(), bytes.len())
}

pub(crate) fn ensure_private_dir(path: &Path) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("create {}", path.display()))?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    let metadata = fs::metadata(path)?;
    if metadata.mode() & 0o077 != 0 || metadata.uid() != unsafe { libc::getuid() } {
        bail!("insecure pane-host runtime directory {}", path.display());
    }
    Ok(())
}

pub(crate) fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true).mode(0o600);
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(())
}

fn atomic_write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension(format!("tmp-{}", Uuid::new_v4().simple()));
    write_private(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn write_descriptor(path: &Path, descriptor: &RuntimeDescriptor) -> Result<()> {
    atomic_write_private(path, &serde_json::to_vec_pretty(descriptor)?)
}

pub fn read_descriptor(path: &Path) -> Result<RuntimeDescriptor> {
    verify_private_file(path)?;
    let mut descriptor: RuntimeDescriptor = serde_json::from_slice(&fs::read(path)?)?;
    descriptor.codex_instance = descriptor.named_codex_instance();
    if descriptor.protocol_version != HOST_PROTOCOL_VERSION {
        bail!(
            "incompatible pane-host protocol {}",
            descriptor.protocol_version
        );
    }
    Ok(descriptor)
}

fn verify_private_file(path: &Path) -> Result<()> {
    let metadata = fs::metadata(path)?;
    if metadata.mode() & 0o077 != 0 || metadata.uid() != unsafe { libc::getuid() } {
        bail!("insecure pane-host file {}", path.display());
    }
    Ok(())
}

pub(crate) fn random_credential() -> Result<String> {
    let mut bytes = [0u8; 32];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

pub fn write_handoff_marker(path: &Path, marker: &RebootHandoffMarker) -> Result<()> {
    atomic_write_private(path, &serde_json::to_vec_pretty(marker)?)
}

pub fn read_handoff_marker(path: &Path) -> Result<RebootHandoffMarker> {
    verify_private_file(path)?;
    let marker: RebootHandoffMarker = serde_json::from_slice(&fs::read(path)?)?;
    if marker.protocol_version != HOST_PROTOCOL_VERSION || marker.deadline_unix_ms < now_unix_ms() {
        bail!("pane-host reboot handoff marker is incompatible or expired");
    }
    Ok(marker)
}

pub fn write_frame<T: Serialize>(stream: &mut UnixStream, value: &T) -> Result<()> {
    let body = serde_json::to_vec(value)?;
    if body.len() > MAX_FRAME_BYTES {
        bail!("pane-host frame exceeds {MAX_FRAME_BYTES} bytes");
    }
    stream.write_all(&(body.len() as u32).to_be_bytes())?;
    stream.write_all(&body)?;
    stream.flush()?;
    Ok(())
}

pub fn read_frame<T: DeserializeOwned>(stream: &mut UnixStream) -> Result<T> {
    let mut len = [0u8; 4];
    stream.read_exact(&mut len)?;
    let len = u32::from_be_bytes(len) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        bail!("invalid pane-host frame length {len}");
    }
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    serde_json::from_slice(&body).context("decode pane-host frame")
}

fn sanitize(value: &str) -> String {
    value
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

pub fn tmux_socket_name(project_id: Uuid) -> String {
    format!("apas-{}", sanitize(&project_id.to_string()))
}

fn tmux_has_session(project_id: Uuid, session_name: &str) -> bool {
    Command::new("tmux")
        .args([
            "-L",
            &tmux_socket_name(project_id),
            "has-session",
            "-t",
            session_name,
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

pub fn runtime_is_live(descriptor: &RuntimeDescriptor) -> bool {
    tmux_has_session(descriptor.project_id, &descriptor.session_name)
}

pub fn persistent_hosting_available() -> bool {
    let executable = crate::update::resolve_preferred_apas_executable();
    cfg!(unix)
        && Command::new("tmux")
            .arg("-V")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
        && Command::new(executable)
            .args(["pane-host", "--help"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
            .is_ok_and(|output| {
                // A generic --help handler (including a Rust test harness)
                // can exit successfully without supporting pane-host at all.
                output.status.success()
                    && output
                        .stdout
                        .windows(b"--runtime-dir".len())
                        .any(|window| window == b"--runtime-dir")
            })
        && runtime_root().is_ok()
}

pub fn launch_host(
    project_id: Uuid,
    pane_id: u32,
    login: Option<CodexLogin<'_>>,
) -> Result<(RuntimeDescriptor, String, RuntimePaths)> {
    if !persistent_hosting_available() {
        bail!("persistent pane hosting prerequisites are unavailable");
    }
    if project_tombstone(project_id)?.exists() {
        bail!("project pane-host cleanup is in progress");
    }
    let runtime_id = Uuid::new_v4();
    let instance_id = Uuid::new_v4();
    let paths = runtime_paths(project_id, pane_id, runtime_id)?;
    let credential = random_credential()?;
    write_private(&paths.credential, credential.as_bytes())?;
    let session_name = host_session_name(pane_id, runtime_id, login);
    let descriptor = RuntimeDescriptor {
        protocol_version: HOST_PROTOCOL_VERSION,
        project_id,
        pane_id,
        runtime_id,
        instance_id,
        owner_uid: unsafe { libc::getuid() },
        controller_generation: 1,
        controller_id: None,
        session_name: session_name.clone(),
        socket_path: paths.socket.clone(),
        credential_path: paths.credential.clone(),
        created_at_unix_ms: now_unix_ms(),
        codex_instance: login.map(|login| login.instance.to_string()),
    };
    write_descriptor(&paths.descriptor, &descriptor)?;

    let installed = crate::update::resolve_preferred_apas_executable();
    let executable = match host_local_executable(&installed) {
        Ok(local) => local,
        Err(error) => {
            tracing::warn!(
                pane_id,
                %error,
                installed = %installed.display(),
                "pane-host will run from the shared install path"
            );
            installed
        }
    };
    let output = Command::new("tmux")
        .arg("-L")
        .arg(tmux_socket_name(project_id))
        .arg("new-session")
        .arg("-d")
        .arg("-s")
        .arg(&session_name)
        .arg(executable)
        .arg("pane-host")
        .arg("--runtime-dir")
        .arg(&paths.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()?;
    if !output.status.success() {
        let _ = fs::remove_dir_all(&paths.dir);
        bail!(
            "tmux pane-host launch failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok((descriptor, credential, paths))
}

pub fn list_project_descriptors(project_id: Uuid) -> Result<Vec<(PathBuf, RuntimeDescriptor)>> {
    let root = project_runtime_root(project_id)?;
    // Hosts an APAS from before the macOS runtime dir started on a Mac are
    // under its old root. A Mac's first Reboot to update would otherwise
    // never adopt them: each tab got a fresh provider while the old one ran
    // on, detached, until its lease ended. Descriptors carry absolute socket
    // and credential paths, so adopting and ending such a host is unchanged.
    let legacy: Vec<PathBuf> = crate::config::Config::legacy_daemon_state_dirs()
        .into_iter()
        .map(|dir| dir.join("ph").join(short_uuid(project_id)))
        .filter(|dir| *dir != root)
        .collect();
    list_project_descriptors_in(&root, &legacy, project_id)
}

/// The descriptors under `root`, which must be readable, then under each of
/// `legacy`, which may be absent. Only `root` is tidied: an unreadable entry
/// under a legacy root may be a live host this binary cannot read, and
/// removing its files would leave it unreachable.
fn list_project_descriptors_in(
    root: &Path,
    legacy: &[PathBuf],
    project_id: Uuid,
) -> Result<Vec<(PathBuf, RuntimeDescriptor)>> {
    let mut descriptors = list_descriptors_under(root, project_id, true)?;
    for dir in legacy {
        if let Ok(found) = list_descriptors_under(dir, project_id, false) {
            descriptors.extend(found);
        }
    }
    Ok(descriptors)
}

fn list_descriptors_under(
    root: &Path,
    project_id: Uuid,
    remove_unreadable: bool,
) -> Result<Vec<(PathBuf, RuntimeDescriptor)>> {
    let mut descriptors = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name() == "tombstone" {
            continue;
        }
        let path = entry.path().join("runtime.json");
        if !path.is_file() {
            continue;
        }
        match read_descriptor(&path) {
            Ok(descriptor) if descriptor.project_id == project_id => {
                descriptors.push((path, descriptor));
            }
            Ok(_) | Err(_) if remove_unreadable => {
                let _ = fs::remove_dir_all(entry.path());
            }
            Ok(_) | Err(_) => {}
        }
    }
    Ok(descriptors)
}

pub fn descriptor_for_pane(
    project_id: Uuid,
    pane_id: u32,
) -> Result<Option<(PathBuf, RuntimeDescriptor)>> {
    Ok(list_project_descriptors(project_id)?
        .into_iter()
        .find(|(_, descriptor)| descriptor.pane_id == pane_id))
}

/// End this pane's hosts whose process runs on another Codex login than
/// `login` (`None` is the Default login), which includes an earlier sign-in to
/// the same instance. An error means one may still run.
pub fn end_hosts_on_another_login(
    project_id: Uuid,
    pane_id: u32,
    login: Option<CodexLogin<'_>>,
) -> Result<usize> {
    end_hosts_where(project_id, pane_id, |host| !host.runs_on(login))
}

/// End every host of a pane that may not run.
pub fn end_pane_hosts(project_id: Uuid, pane_id: u32) -> Result<usize> {
    end_hosts_where(project_id, pane_id, |_| true)
}

fn end_hosts_where(
    project_id: Uuid,
    pane_id: u32,
    ends: impl Fn(&RuntimeDescriptor) -> bool,
) -> Result<usize> {
    let mut ended = 0;
    for (_, descriptor) in list_project_descriptors(project_id)? {
        if descriptor.pane_id == pane_id && ends(&descriptor) {
            tracing::warn!(
                pane_id,
                runtime_id = %descriptor.runtime_id,
                "ending a pane host that this pane may not adopt"
            );
            terminate_tmux_host(&descriptor)?;
            ended += 1;
        }
    }
    Ok(ended)
}

pub fn terminate_tmux_host(descriptor: &RuntimeDescriptor) -> Result<()> {
    if tmux_has_session(descriptor.project_id, &descriptor.session_name) {
        let status = Command::new("tmux")
            .args([
                "-L",
                &tmux_socket_name(descriptor.project_id),
                "kill-session",
                "-t",
                &descriptor.session_name,
            ])
            .status()?;
        if !status.success() {
            bail!(
                "failed to kill pane-host tmux session {}",
                descriptor.session_name
            );
        }
    }
    if let Some(dir) = descriptor.socket_path.parent() {
        let _ = fs::remove_dir_all(dir);
    }
    prune_project_runtime_root(descriptor.project_id);
    Ok(())
}

pub fn shutdown_project_hosts(project_id: Uuid) -> Result<usize> {
    tombstone_project_hosts(project_id)?;
    let mut count = 0;
    for (_, descriptor) in list_project_descriptors(project_id)? {
        terminate_tmux_host(&descriptor)?;
        count += 1;
    }
    clear_project_host_tombstone(project_id);
    Ok(count)
}

pub fn reconcile_project_hosts(
    project_id: Uuid,
    configured_terminal_panes: &std::collections::HashSet<u32>,
) -> Result<usize> {
    let mut removed = 0;
    for (_, descriptor) in list_project_descriptors(project_id)? {
        if !configured_terminal_panes.contains(&descriptor.pane_id) {
            terminate_tmux_host(&descriptor)?;
            removed += 1;
        }
    }
    Ok(removed)
}

#[derive(Debug)]
struct Ring {
    chunks: VecDeque<OutputChunk>,
    bytes: usize,
    truncated: bool,
}

impl Ring {
    fn new() -> Self {
        Self {
            chunks: VecDeque::new(),
            bytes: 0,
            truncated: false,
        }
    }

    fn push(&mut self, chunk: OutputChunk) {
        self.bytes += chunk.data.len();
        self.chunks.push_back(chunk);
        while self.bytes > OUTPUT_RING_MAX_BYTES {
            if let Some(oldest) = self.chunks.pop_front() {
                self.bytes = self.bytes.saturating_sub(oldest.data.len());
                self.truncated = true;
            } else {
                break;
            }
        }
    }

    fn bounds(&self) -> (u64, u64, bool) {
        (
            self.chunks.front().map(|chunk| chunk.seq).unwrap_or(0),
            self.chunks.back().map(|chunk| chunk.seq).unwrap_or(0),
            self.truncated,
        )
    }
}

struct HostedProcess {
    writer: Mutex<Box<dyn Write + Send>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    child: Mutex<Box<dyn portable_pty::Child + Send + Sync>>,
    provider_pid: Option<u32>,
    process_group_id: Option<i32>,
    /// What an exited provider left in its group. `None` until it is reaped:
    /// so long the number is its own. Held while reaping and while signalling.
    left_behind: Mutex<Option<ProviderGroup>>,
    lifecycle: Mutex<(TerminalLifecycle, Option<String>)>,
    ring: Mutex<Ring>,
    next_seq: AtomicU64,
    shutting_down: AtomicBool,
}

impl HostedProcess {
    #[allow(clippy::too_many_arguments)]
    fn spawn(
        provider: Provider,
        binary_path: &str,
        cwd: &str,
        env: &[(String, String)],
        conversation_id: Uuid,
        resume: bool,
        initial_prompt: Option<&str>,
        project_id: Uuid,
        pane_id: u32,
    ) -> Result<Arc<Self>> {
        let pair = native_pty_system().openpty(PtySize {
            rows: DEFAULT_ROWS,
            cols: DEFAULT_COLS,
            pixel_width: 0,
            pixel_height: 0,
        })?;
        // Spawn the provider directly so portable_pty's pre_exec `setsid()`
        // + `TIOCSCTTY` leave it the session leader with the pty as its
        // controlling terminal and as the pty's foreground process group.
        // Wrapping the binary in an extra `setsid` would fork it into a new
        // session without a controlling terminal, so resizes (TIOCSWINSZ)
        // never deliver SIGWINCH to it and TUIs that cache the terminal
        // size at startup (opencode's opentui) stay stuck at the initial
        // 80-column width. Cleanup still terminates the whole tree because
        // the direct child is a session/process-group leader.
        let mut command = crate::terminal_pane::terminal_command(&provider, binary_path);
        // Install Claude's SessionStart hook, which is how this pane's
        // transcript is identified rather than guessed. Returns None for other
        // providers and on any failure, which leaves the pane starting normally.
        let mut env = env.to_vec();
        let settings =
            crate::claude_session_hook::prepare(&provider, project_id, pane_id, &mut env);
        let extension =
            crate::omp_activity::prepare(&provider, project_id, pane_id, conversation_id, &mut env);
        if let Some(extension) = extension {
            command.arg("--extension");
            command.arg(extension);
        }
        let env: &[(String, String)] = &env;
        for arg in crate::terminal_pane::terminal_args_for(
            &provider,
            conversation_id,
            resume,
            initial_prompt,
            settings.as_deref(),
            env,
        ) {
            command.arg(arg);
        }
        command.cwd(cwd);
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        for (key, value) in env {
            command.env(key, value);
        }
        let child = pair.slave.spawn_command(command)?;
        drop(pair.slave);
        let provider_pid = child.process_id();
        let reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let process = Arc::new(Self {
            writer: Mutex::new(writer),
            master: Mutex::new(pair.master),
            child: Mutex::new(child),
            provider_pid,
            process_group_id: provider_pid.map(|pid| pid as i32),
            left_behind: Mutex::new(None),
            lifecycle: Mutex::new((TerminalLifecycle::Running, None)),
            ring: Mutex::new(Ring::new()),
            next_seq: AtomicU64::new(0),
            shutting_down: AtomicBool::new(false),
        });
        Self::start_reader(&process, reader);
        Ok(process)
    }

    fn start_reader(process: &Arc<Self>, mut reader: Box<dyn Read + Send>) {
        let process = Arc::clone(process);
        thread::spawn(move || {
            let mut buf = vec![0u8; READ_CHUNK_BYTES];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(len) => {
                        let seq = process.next_seq.fetch_add(1, Ordering::Relaxed);
                        if let Ok(mut ring) = process.ring.lock() {
                            ring.push(OutputChunk {
                                seq,
                                data: buf[..len].to_vec(),
                            });
                        }
                    }
                    Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            if !process.shutting_down.load(Ordering::Relaxed) {
                let status = process
                    .reap()
                    .map(|status| format!("exited with status {status:?}"));
                tracing::info!(
                    pid = ?process.provider_pid,
                    status = status.as_deref().unwrap_or("unknown"),
                    "hosted provider exited"
                );
                if let Ok(mut lifecycle) = process.lifecycle.lock() {
                    *lifecycle = (TerminalLifecycle::Exited, status);
                }
            }
        });
    }

    /// Wait for the provider to exit, and reap it.
    ///
    /// Afterwards its number may be given to another group, and this host can
    /// live on for days. So what the provider leaves in its group is noted
    /// first, while the number is still its own.
    fn reap(&self) -> Option<portable_pty::ExitStatus> {
        let exited = self
            .process_group_id
            .is_some_and(provider_group::wait_without_reaping);
        let mut left_behind = self.left_behind.lock().ok()?;
        if exited {
            *left_behind = self.process_group_id.map(ProviderGroup::of_unreaped_child);
            return self.child.lock().ok()?.wait().ok();
        }
        // Reaped already, by a shutdown that has signalled the group.
        *left_behind = self.process_group_id.map(ProviderGroup::unproven);
        drop(left_behind);
        self.child.lock().ok()?.wait().ok()
    }

    /// Signal the provider's group, unless the number may be another's by now.
    fn signal_group(&self, signal: libc::c_int) {
        let (Some(group), Ok(mut left_behind)) = (self.process_group_id, self.left_behind.lock())
        else {
            return;
        };
        match left_behind.as_mut() {
            Some(left_behind) => {
                left_behind.signal(signal);
            }
            None => {
                // SAFETY: kill takes no pointers. The provider was not reaped,
                // so the number is its own, and `spawn` made it a leader.
                unsafe { libc::kill(-group, signal) };
            }
        }
    }

    fn shutdown(&self) {
        if self.shutting_down.swap(true, Ordering::SeqCst) {
            return;
        }
        tracing::info!(pid = ?self.provider_pid, "hosted provider shutdown");
        self.signal_group(libc::SIGTERM);
        thread::sleep(Duration::from_millis(500));
        self.signal_group(libc::SIGKILL);
        if let Ok(mut child) = self.child.lock() {
            provider_group::end_child(child.as_mut());
        }
    }
}

/// The listener is non-blocking so the loop can check its lease and the
/// tombstone. On macOS and the BSDs an accepted socket inherits that mode
/// (Linux's does not), and the controller's reads and writes then fail with
/// "would block" whenever no frame is waiting: the host dropped every
/// controller right after adopting it, and the tab read "pane-host controller
/// disconnected: failed to fill whole buffer" while its agent ran on unseen
/// (the owner's Mac, 2026-11-15). Every connection is served blocking.
fn make_blocking(stream: &UnixStream) -> std::io::Result<()> {
    stream.set_nonblocking(false)
}

/// The uid of the process at the other end of `stream`. `None` when the
/// platform cannot say, which the caller refuses: skipping the check on a
/// platform without `SO_PEERCRED` used to drop it without a word.
fn peer_uid(stream: &UnixStream) -> Option<u32> {
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    unsafe {
        let mut uid: libc::uid_t = 0;
        let mut gid: libc::gid_t = 0;
        if libc::getpeereid(std::os::fd::AsRawFd::as_raw_fd(stream), &mut uid, &mut gid) == 0 {
            return Some(uid);
        }
    }
    #[cfg(target_os = "linux")]
    return peer_option::<libc::ucred>(stream, libc::SOL_SOCKET, libc::SO_PEERCRED)
        .map(|cred| cred.uid);
    #[cfg(not(target_os = "linux"))]
    None
}

/// The pid of the process at the other end of `stream`: for a controller, the
/// pane host, which is the parent of its provider. `None` when the platform
/// cannot say.
pub(crate) fn peer_pid(stream: &UnixStream) -> Option<i32> {
    #[cfg(target_os = "linux")]
    let pid = peer_option::<libc::ucred>(stream, libc::SOL_SOCKET, libc::SO_PEERCRED)?.pid;
    #[cfg(target_os = "macos")]
    let pid = peer_option::<libc::pid_t>(stream, libc::SOL_LOCAL, libc::LOCAL_PEERPID)?;
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let pid = {
        let _ = stream;
        0
    };
    (pid > 0).then_some(pid)
}

/// A socket option about the peer. `T` has to be the plain C type of it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn peer_option<T: Copy>(stream: &UnixStream, level: libc::c_int, option: libc::c_int) -> Option<T> {
    let mut len = std::mem::size_of::<T>() as libc::socklen_t;
    // SAFETY: the kernel writes at most `len` bytes, the size of `value`, and
    // every bit pattern of the two C types used here is valid.
    unsafe {
        let mut value: T = std::mem::zeroed();
        (libc::getsockopt(
            std::os::fd::AsRawFd::as_raw_fd(stream),
            level,
            option,
            std::ptr::addr_of_mut!(value).cast(),
            &mut len,
        ) == 0)
            .then_some(value)
    }
}

fn validate_identity(
    descriptor: &RuntimeDescriptor,
    credential: &str,
    supplied_credential: &str,
    project_id: Uuid,
    pane_id: u32,
    runtime_id: Uuid,
) -> Result<()> {
    // Avoid leaking how much of the bearer credential matched through a
    // timing side channel. The socket and credential file are already
    // owner-only, but authentication should remain robust on its own.
    let expected = credential.as_bytes();
    let supplied = supplied_credential.as_bytes();
    let mut mismatch = expected.len() ^ supplied.len();
    for index in 0..expected.len().max(supplied.len()) {
        mismatch |= usize::from(
            expected.get(index).copied().unwrap_or_default()
                ^ supplied.get(index).copied().unwrap_or_default(),
        );
    }
    if mismatch != 0 {
        bail!("invalid pane-host credential");
    }
    if descriptor.project_id != project_id
        || descriptor.pane_id != pane_id
        || descriptor.runtime_id != runtime_id
    {
        bail!("pane-host runtime identity mismatch");
    }
    Ok(())
}

fn validate_controller_generation(
    descriptor: &RuntimeDescriptor,
    controller_id: Uuid,
    controller_generation: u64,
) -> Result<()> {
    if controller_generation < descriptor.controller_generation
        || (controller_generation == descriptor.controller_generation
            && descriptor
                .controller_id
                .is_some_and(|current| current != controller_id))
    {
        bail!("stale pane-host controller generation");
    }
    Ok(())
}

fn serve_controller(
    mut stream: UnixStream,
    descriptor_path: &Path,
    descriptor: &mut RuntimeDescriptor,
    credential: &str,
    process: &mut Option<Arc<HostedProcess>>,
    shutdown: &Arc<AtomicBool>,
) -> Result<bool> {
    if project_tombstone(descriptor.project_id)?.exists() {
        bail!("project pane-host cleanup is in progress");
    }
    match peer_uid(&stream) {
        Some(uid) if uid == descriptor.owner_uid => {}
        Some(_) => bail!("pane-host peer uid mismatch"),
        None => bail!("pane-host cannot verify its peer's uid"),
    }
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    let first = read_frame::<ControllerToHost>(&mut stream)?;
    // Close the check/read race: cleanup may begin while a delayed controller
    // is authenticating. Never grant or refresh a lease after tombstoning.
    if project_tombstone(descriptor.project_id)?.exists() {
        bail!("project pane-host cleanup began during controller authentication");
    }
    let (controller_id, controller_generation, acknowledged_seq, reboot_detach) = match first {
        ControllerToHost::Create {
            protocol_version,
            credential: supplied,
            project_id,
            pane_id,
            runtime_id,
            controller_id,
            controller_generation,
            provider,
            binary_path,
            cwd,
            env,
            conversation_id,
            resume,
            initial_prompt,
            ..
        } => {
            if protocol_version != HOST_PROTOCOL_VERSION || process.is_some() {
                bail!("incompatible or duplicate pane-host create");
            }
            validate_identity(
                descriptor, credential, &supplied, project_id, pane_id, runtime_id,
            )?;
            *process = Some(HostedProcess::spawn(
                provider,
                &binary_path,
                &cwd,
                &env,
                conversation_id,
                resume,
                initial_prompt.as_deref(),
                project_id,
                pane_id,
            )?);
            (controller_id, controller_generation, None, false)
        }
        ControllerToHost::Adopt {
            protocol_version,
            credential: supplied,
            project_id,
            pane_id,
            runtime_id,
            controller_id,
            controller_generation,
            acknowledged_seq,
            ..
        } => {
            if protocol_version != HOST_PROTOCOL_VERSION || process.is_none() {
                bail!("incompatible or unavailable pane-host runtime");
            }
            validate_identity(
                descriptor, credential, &supplied, project_id, pane_id, runtime_id,
            )?;
            validate_controller_generation(descriptor, controller_id, controller_generation)?;
            (
                controller_id,
                controller_generation,
                acknowledged_seq,
                false,
            )
        }
        _ => bail!("first pane-host frame must create or adopt"),
    };

    descriptor.controller_generation = controller_generation;
    descriptor.controller_id = Some(controller_id);
    write_descriptor(descriptor_path, descriptor)?;
    let process_ref = process
        .as_ref()
        .context("pane-host process missing")?
        .clone();
    let (lifecycle, status) = process_ref
        .lifecycle
        .lock()
        .map(|value| value.clone())
        .unwrap_or((TerminalLifecycle::Unknown, None));
    let (oldest_seq, current_seq, truncated) = process_ref
        .ring
        .lock()
        .map(|ring| ring.bounds())
        .unwrap_or((0, 0, false));
    write_frame(
        &mut stream,
        &HostToController::Adopted {
            protocol_version: HOST_PROTOCOL_VERSION,
            runtime_id: descriptor.runtime_id,
            instance_id: descriptor.instance_id,
            provider_pid: process_ref.provider_pid,
            process_group_id: process_ref.process_group_id,
            lifecycle,
            status: status.clone(),
            oldest_seq,
            current_seq,
            truncated,
            controller_generation,
        },
    )?;

    let initial = process_ref
        .ring
        .lock()
        .map(|ring| ring.chunks.iter().cloned().collect::<Vec<_>>())
        .unwrap_or_default();
    let mut last_sent = acknowledged_seq;
    for chunk in initial {
        if last_sent.is_none_or(|seq| chunk.seq > seq) {
            write_frame(
                &mut stream,
                &HostToController::Output {
                    seq: chunk.seq,
                    data: chunk.data,
                },
            )?;
            last_sent = Some(chunk.seq);
        }
    }

    stream.set_read_timeout(None)?;
    // The controller deliberately applies backpressure while its bounded
    // server queue is full (most visibly while apas-server is restarting).
    // A write timeout here mistakes that healthy-but-stalled controller for a
    // dead one, drops the lease, and eventually kills the provider. Leave the
    // output side blocking: HostedProcess drains the PTY on its own thread and
    // retains a bounded ring, while the command reader below remains able to
    // accept input, resize, detach, and shutdown frames.
    stream.set_write_timeout(None)?;
    let connected = Arc::new(AtomicBool::new(true));
    let reboot = Arc::new(AtomicBool::new(reboot_detach));
    let mut reader = stream.try_clone()?;
    let process_for_reader = process_ref.clone();
    let connected_for_reader = connected.clone();
    let reboot_for_reader = reboot.clone();
    let shutdown_for_reader = shutdown.clone();
    thread::spawn(move || {
        while connected_for_reader.load(Ordering::Relaxed) {
            match read_frame::<ControllerToHost>(&mut reader) {
                Ok(ControllerToHost::Input { data }) => {
                    if let Ok(mut writer) = process_for_reader.writer.lock() {
                        let _ = writer.write_all(&data);
                        let _ = writer.flush();
                    }
                }
                Ok(ControllerToHost::Resize { cols, rows }) if cols > 0 && rows > 0 => {
                    if let Ok(master) = process_for_reader.master.lock() {
                        let _ = master.resize(PtySize {
                            rows,
                            cols,
                            pixel_width: 0,
                            pixel_height: 0,
                        });
                    }
                }
                Ok(ControllerToHost::Ack { .. }) => {}
                Ok(ControllerToHost::Detach { reboot: requested }) => {
                    reboot_for_reader.store(requested, Ordering::Relaxed);
                    break;
                }
                Ok(ControllerToHost::Shutdown | ControllerToHost::EndExited) => {
                    process_for_reader.shutdown();
                    shutdown_for_reader.store(true, Ordering::SeqCst);
                    break;
                }
                Ok(_) | Err(_) => break,
            }
        }
        connected_for_reader.store(false, Ordering::SeqCst);
        // With an intentionally unbounded output write, a detach/shutdown (or
        // a controller crash noticed by this reader) must wake the writer in
        // `serve_controller`. Shutting down either clone affects the shared
        // socket and makes the blocked write return immediately.
        let _ = reader.shutdown(Shutdown::Both);
    });

    let mut sent_state = (lifecycle, status);
    while connected.load(Ordering::Relaxed) && !shutdown.load(Ordering::Relaxed) {
        let chunks = process_ref
            .ring
            .lock()
            .map(|ring| {
                ring.chunks
                    .iter()
                    .filter(|chunk| last_sent.is_none_or(|seq| chunk.seq > seq))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for chunk in chunks {
            if write_frame(
                &mut stream,
                &HostToController::Output {
                    seq: chunk.seq,
                    data: chunk.data,
                },
            )
            .is_err()
            {
                connected.store(false, Ordering::SeqCst);
                break;
            }
            last_sent = Some(chunk.seq);
        }
        let state = process_ref
            .lifecycle
            .lock()
            .map(|value| value.clone())
            .unwrap_or((TerminalLifecycle::Unknown, None));
        if state != sent_state {
            if write_frame(
                &mut stream,
                &HostToController::State {
                    lifecycle: state.0,
                    status: state.1.clone(),
                },
            )
            .is_err()
            {
                connected.store(false, Ordering::SeqCst);
                break;
            }
            sent_state = state;
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(reboot.load(Ordering::Relaxed))
}

fn run_host_with_grace(
    runtime_dir: PathBuf,
    adoption_grace: Duration,
    reboot_grace: Duration,
) -> Result<()> {
    ensure_private_dir(&runtime_dir)?;
    let descriptor_path = runtime_dir.join("runtime.json");
    let mut descriptor = read_descriptor(&descriptor_path)?;
    if descriptor.socket_path.parent() != Some(runtime_dir.as_path()) {
        bail!("pane-host descriptor socket escaped runtime directory");
    }
    verify_private_file(&descriptor.credential_path)?;
    let credential = fs::read_to_string(&descriptor.credential_path)?;
    tracing::info!(
        pid = std::process::id(),
        pane_id = descriptor.pane_id,
        project_id = %descriptor.project_id,
        runtime_id = %descriptor.runtime_id,
        session = %descriptor.session_name,
        executable = ?std::env::current_exe().ok(),
        adoption_grace_seconds = adoption_grace.as_secs(),
        "pane-host started"
    );
    let _ = fs::remove_file(&descriptor.socket_path);
    let listener = UnixListener::bind(&descriptor.socket_path)?;
    fs::set_permissions(&descriptor.socket_path, fs::Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let mut process = None;
    let mut detached_at = Instant::now();
    let mut detached_grace = adoption_grace;

    while !shutdown.load(Ordering::Relaxed) {
        if project_tombstone(descriptor.project_id)?.exists() {
            tracing::info!(
                pane_id = descriptor.pane_id,
                "pane-host stopping for project tombstone"
            );
            break;
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if let Err(error) = make_blocking(&stream) {
                    tracing::warn!(%error, pane_id = descriptor.pane_id, "pane-host controller rejected");
                    continue;
                }
                match serve_controller(
                    stream,
                    &descriptor_path,
                    &mut descriptor,
                    credential.trim(),
                    &mut process,
                    &shutdown,
                ) {
                    Ok(reboot) => {
                        detached_at = Instant::now();
                        detached_grace = if reboot { reboot_grace } else { adoption_grace };
                        tracing::info!(
                            pane_id = descriptor.pane_id,
                            runtime_id = %descriptor.runtime_id,
                            host_protocol = HOST_PROTOCOL_VERSION,
                            reboot,
                            detached_runtime_count = 1,
                            lease_seconds = detached_grace.as_secs(),
                            "pane-host controller detached"
                        );
                    }
                    Err(error) => {
                        tracing::warn!(%error, pane_id = descriptor.pane_id, "pane-host controller rejected");
                    }
                }
            }
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                if process.is_some() && detached_at.elapsed() >= detached_grace {
                    tracing::warn!(
                        pane_id = descriptor.pane_id,
                        runtime_id = %descriptor.runtime_id,
                        detached_runtime_count = 1,
                        detached_age_ms = detached_at.elapsed().as_millis(),
                        "pane-host adoption lease expired"
                    );
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(error) => {
                tracing::error!(pane_id = descriptor.pane_id, %error, "pane-host listener failed");
                return Err(error.into());
            }
        }
    }
    tracing::info!(pane_id = descriptor.pane_id, "pane-host exiting");
    if let Some(process) = process {
        process.shutdown();
    }
    drop(listener);
    let _ = fs::remove_dir_all(&runtime_dir);
    Ok(())
}

pub fn run_host(runtime_dir: PathBuf) -> Result<()> {
    let config = crate::config::Config::load().unwrap_or_default();
    let adoption_grace = Duration::from_secs(
        config
            .local
            .pane_host_adoption_grace_seconds
            .clamp(30, 60 * 60),
    );
    let reboot_grace = Duration::from_secs(
        config
            .local
            .pane_host_reboot_grace_seconds
            .clamp(60, 2 * 60 * 60),
    );
    run_host_with_grace(runtime_dir, adoption_grace, reboot_grace)
}

pub fn connect_with_retry(path: &Path, timeout: Duration) -> Result<UnixStream> {
    let deadline = Instant::now() + timeout;
    loop {
        match UnixStream::connect(path) {
            Ok(stream) => return Ok(stream),
            Err(error) if Instant::now() < deadline => {
                if !matches!(
                    error.kind(),
                    ErrorKind::NotFound | ErrorKind::ConnectionRefused | ErrorKind::WouldBlock
                ) {
                    tracing::debug!(%error, socket = %path.display(), "pane-host connect retry");
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

pub fn read_credential(path: &Path) -> Result<String> {
    verify_private_file(path)?;
    Ok(fs::read_to_string(path)?.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_connection_accepted_non_blocking_is_served_blocking() {
        // macOS hands out accepted sockets non-blocking when the listener is;
        // stand that in here, since Linux never does it by itself.
        let (served, _client) = UnixStream::pair().unwrap();
        served.set_nonblocking(true).unwrap();
        make_blocking(&served).unwrap();
        served
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let started = Instant::now();
        let mut byte = [0u8; 1];
        let error = (&served).read(&mut byte).unwrap_err();
        assert!(
            started.elapsed() >= Duration::from_millis(250),
            "a read with nothing waiting returned at once ({error})"
        );
    }


    #[test]
    fn host_log_path_mirrors_the_runtime_directory_identity() {
        let root = Path::new("/run/user/3000/apas");
        let runtime_dir = Path::new("/run/user/3000/apas/ph/f150d041ed63/920-57b6c68f1661");
        let path = host_log_path_in(root, runtime_dir).unwrap();
        assert_eq!(
            path,
            Path::new("/run/user/3000/apas/pane-host-logs/f150d041ed63/920-57b6c68f1661.log")
        );
        assert!(host_log_path_in(root, Path::new("/")).is_err());
    }

    #[test]
    fn host_local_executable_copy_is_private_shared_by_content_and_pruned() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("apas");
        fs::write(&source, "#!/bin/sh\necho apas 0.0\n").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();

        let bin_dir = root.path().join("pane-host");
        let copy = host_local_executable_in(&bin_dir, &source).unwrap();
        assert!(copy.starts_with(&bin_dir));
        let metadata = fs::metadata(&copy).unwrap();
        assert_eq!(metadata.mode() & 0o777, 0o700);
        assert_eq!(fs::read(&copy).unwrap(), fs::read(&source).unwrap());

        // Same content, same copy: nothing is rewritten.
        let first_ino = metadata.ino();
        let again = host_local_executable_in(&bin_dir, &source).unwrap();
        assert_eq!(again, copy);
        assert_eq!(fs::metadata(&again).unwrap().ino(), first_ino);

        // A new install is a new copy, and the old one stays until it ages
        // out — a host may still be running from it.
        fs::write(&source, "#!/bin/sh\necho apas 0.1\n").unwrap();
        let newer = host_local_executable_in(&bin_dir, &source).unwrap();
        assert_ne!(newer, copy);
        assert!(copy.exists());
        prune_stale_files(copy.parent().unwrap(), Some(&newer), Duration::ZERO);
        assert!(
            !copy.exists(),
            "superseded copy should be pruned once stale"
        );
        assert!(newer.exists(), "the copy in use is never pruned");

        // A copy that cannot run here is not offered.
        fs::write(&source, "not an executable\n").unwrap();
        assert!(host_local_executable_in(&bin_dir, &source).is_err());
    }

    #[test]
    fn content_fingerprint_is_stable_and_content_sensitive() {
        assert_eq!(content_fingerprint(b"abc"), content_fingerprint(b"abc"));
        assert_ne!(content_fingerprint(b"abc"), content_fingerprint(b"abd"));
        assert!(content_fingerprint(b"abc").ends_with("-3"));
    }

    fn test_runtime(
        root: &tempfile::TempDir,
        pane_id: u32,
    ) -> (PathBuf, RuntimeDescriptor, String) {
        let runtime_dir = root.path().join(format!("runtime-{pane_id}"));
        ensure_private_dir(&runtime_dir).unwrap();
        let credential = format!("test-credential-{pane_id}");
        let credential_path = runtime_dir.join("credential");
        write_private(&credential_path, credential.as_bytes()).unwrap();
        let descriptor = RuntimeDescriptor {
            protocol_version: HOST_PROTOCOL_VERSION,
            project_id: Uuid::new_v4(),
            pane_id,
            runtime_id: Uuid::new_v4(),
            instance_id: Uuid::new_v4(),
            owner_uid: unsafe { libc::getuid() },
            controller_generation: 1,
            controller_id: None,
            session_name: format!("test-{pane_id}"),
            socket_path: runtime_dir.join("c.sock"),
            credential_path,
            created_at_unix_ms: now_unix_ms(),
            codex_instance: None,
        };
        write_descriptor(&runtime_dir.join("runtime.json"), &descriptor).unwrap();
        (runtime_dir, descriptor, credential)
    }

    fn create_test_process(
        stream: &mut UnixStream,
        descriptor: &RuntimeDescriptor,
        credential: &str,
        provider_path: &Path,
    ) -> HostToController {
        write_frame(
            stream,
            &ControllerToHost::Create {
                protocol_version: HOST_PROTOCOL_VERSION,
                credential: credential.to_string(),
                project_id: descriptor.project_id,
                pane_id: descriptor.pane_id,
                runtime_id: descriptor.runtime_id,
                controller_id: Uuid::new_v4(),
                controller_generation: 1,
                provider: Provider::Claude,
                binary_path: provider_path.to_string_lossy().to_string(),
                cwd: provider_path
                    .parent()
                    .unwrap()
                    .to_string_lossy()
                    .to_string(),
                env: Vec::new(),
                conversation_id: Uuid::new_v4(),
                resume: false,
                initial_prompt: None,
            },
        )
        .unwrap();
        read_frame(stream).unwrap()
    }

    #[test]
    fn frame_round_trip_and_malformed_limit() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("test.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let writer = thread::spawn(move || {
            let mut stream = UnixStream::connect(socket).unwrap();
            write_frame(&mut stream, &ControllerToHost::Ack { seq: 9 }).unwrap();
        });
        let (mut stream, _) = listener.accept().unwrap();
        assert!(matches!(
            read_frame(&mut stream).unwrap(),
            ControllerToHost::Ack { seq: 9 }
        ));
        writer.join().unwrap();

        for length in [0_u32, (MAX_FRAME_BYTES as u32) + 1] {
            let (mut writer, mut reader) = UnixStream::pair().unwrap();
            writer.write_all(&length.to_be_bytes()).unwrap();
            assert!(read_frame::<ControllerToHost>(&mut reader).is_err());
        }
    }

    #[test]
    fn ring_evicts_whole_chunks_and_marks_truncation() {
        let mut ring = Ring::new();
        ring.push(OutputChunk {
            seq: 1,
            data: vec![1; OUTPUT_RING_MAX_BYTES],
        });
        ring.push(OutputChunk {
            seq: 2,
            data: vec![2; 1],
        });
        assert_eq!(ring.chunks.len(), 1);
        assert_eq!(ring.chunks.front().unwrap().seq, 2);
        assert!(ring.truncated);
    }

    #[test]
    fn runtime_files_are_private_and_descriptor_has_no_credential() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("runtime");
        ensure_private_dir(&dir).unwrap();
        let secret = dir.join("credential");
        write_private(&secret, b"super-secret").unwrap();
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&secret).unwrap().permissions().mode() & 0o777,
            0o600
        );

        let descriptor = RuntimeDescriptor {
            protocol_version: HOST_PROTOCOL_VERSION,
            project_id: Uuid::new_v4(),
            pane_id: 4,
            runtime_id: Uuid::new_v4(),
            instance_id: Uuid::new_v4(),
            owner_uid: unsafe { libc::getuid() },
            controller_generation: 1,
            controller_id: None,
            session_name: "test".to_string(),
            socket_path: dir.join("c.sock"),
            credential_path: secret,
            created_at_unix_ms: 1,
            codex_instance: None,
        };
        let encoded = serde_json::to_string(&descriptor).unwrap();
        assert!(!encoded.contains("super-secret"));
    }

    #[test]
    fn identity_mismatch_is_rejected() {
        let descriptor = RuntimeDescriptor {
            protocol_version: HOST_PROTOCOL_VERSION,
            project_id: Uuid::new_v4(),
            pane_id: 7,
            runtime_id: Uuid::new_v4(),
            instance_id: Uuid::new_v4(),
            owner_uid: unsafe { libc::getuid() },
            controller_generation: 1,
            controller_id: None,
            session_name: "test".to_string(),
            socket_path: PathBuf::from("c.sock"),
            credential_path: PathBuf::from("credential"),
            created_at_unix_ms: 1,
            codex_instance: None,
        };
        assert!(validate_identity(
            &descriptor,
            "right",
            "right",
            Uuid::new_v4(),
            descriptor.pane_id,
            descriptor.runtime_id,
        )
        .is_err());
        assert!(validate_identity(
            &descriptor,
            "right",
            "wrong",
            descriptor.project_id,
            descriptor.pane_id,
            descriptor.runtime_id,
        )
        .is_err());

        let current_controller = Uuid::new_v4();
        let mut leased = descriptor.clone();
        leased.controller_generation = 4;
        leased.controller_id = Some(current_controller);
        assert!(validate_controller_generation(&leased, current_controller, 4).is_ok());
        assert!(validate_controller_generation(&leased, Uuid::new_v4(), 4).is_err());
        assert!(validate_controller_generation(&leased, current_controller, 3).is_err());
        assert!(validate_controller_generation(&leased, Uuid::new_v4(), 5).is_ok());
    }

    #[test]
    fn incompatible_descriptor_is_rejected_without_reading_runtime_state() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("runtime.json");
        write_private(
            &path,
            serde_json::to_string(&serde_json::json!({
                "protocol_version": HOST_PROTOCOL_VERSION + 1,
                "project_id": Uuid::new_v4(),
                "pane_id": 1,
                "runtime_id": Uuid::new_v4(),
                "instance_id": Uuid::new_v4(),
                "owner_uid": unsafe { libc::getuid() },
                "controller_generation": 1,
                "session_name": "incompatible",
                "socket_path": root.path().join("c.sock"),
                "credential_path": root.path().join("credential"),
                "created_at_unix_ms": 1,
            }))
            .unwrap()
            .as_bytes(),
        )
        .unwrap();
        assert!(read_descriptor(&path).is_err());
    }

    #[test]
    fn reboot_handoff_markers_are_atomic_private_and_reject_expiry_or_corruption() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("handoff.json");
        let mut marker = RebootHandoffMarker {
            protocol_version: HOST_PROTOCOL_VERSION,
            request_id: Uuid::new_v4(),
            project_id: Uuid::new_v4(),
            expected_executable: PathBuf::from("/usr/bin/apas"),
            expected_version: "26.08.1".to_string(),
            controller_generation: 2,
            runtime_ids: vec![Uuid::new_v4()],
            deadline_unix_ms: now_unix_ms() + 60_000,
        };
        write_handoff_marker(&path, &marker).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            read_handoff_marker(&path).unwrap().request_id,
            marker.request_id
        );

        marker.deadline_unix_ms = now_unix_ms().saturating_sub(1);
        write_handoff_marker(&path, &marker).unwrap();
        assert!(read_handoff_marker(&path).is_err());
        write_private(&path, b"not-json").unwrap();
        assert!(read_handoff_marker(&path).is_err());
    }

    #[test]
    fn provider_exit_is_reported_and_host_shutdown_erases_runtime() {
        let root = tempfile::tempdir().unwrap();
        let (runtime_dir, descriptor, credential) = test_runtime(&root, 21);
        let provider = root.path().join("exiting-provider.sh");
        fs::write(&provider, b"#!/bin/sh\nexit 7\n").unwrap();
        fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();
        let host_dir = runtime_dir.clone();
        let host = thread::spawn(move || {
            run_host_with_grace(host_dir, Duration::from_secs(2), Duration::from_secs(2)).unwrap()
        });
        let mut stream =
            connect_with_retry(&descriptor.socket_path, Duration::from_secs(3)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let HostToController::Adopted { lifecycle, .. } =
            create_test_process(&mut stream, &descriptor, &credential, &provider)
        else {
            panic!("host did not acknowledge provider creation");
        };
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut exited = lifecycle == TerminalLifecycle::Exited;
        while Instant::now() < deadline && !exited {
            if let HostToController::State { lifecycle, .. } = read_frame(&mut stream).unwrap() {
                exited = lifecycle == TerminalLifecycle::Exited;
            }
        }
        assert!(exited, "provider exit was not reported");
        write_frame(&mut stream, &ControllerToHost::Shutdown).unwrap();
        drop(stream);
        host.join().unwrap();
        assert!(!runtime_dir.exists());
    }

    #[test]
    fn slow_controller_does_not_forfeit_the_provider_lease() {
        let root = tempfile::tempdir().unwrap();
        let (runtime_dir, descriptor, credential) = test_runtime(&root, 23);
        let provider = root.path().join("chatty-provider.sh");
        fs::write(
            &provider,
            b"#!/bin/sh\nhead -c 2097152 /dev/zero\nprintf '\\nready\\n'\nwhile IFS= read -r line; do printf 'echo:%s\\n' \"$line\"; done\n",
        )
        .unwrap();
        fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();
        let host_dir = runtime_dir.clone();
        let host = thread::spawn(move || {
            run_host_with_grace(host_dir, Duration::from_secs(15), Duration::from_secs(2)).unwrap()
        });

        let mut stream =
            connect_with_retry(&descriptor.socket_path, Duration::from_secs(3)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        assert!(matches!(
            create_test_process(&mut stream, &descriptor, &credential, &provider),
            HostToController::Adopted { .. }
        ));

        // A server restart can stop the controller from draining terminal
        // frames while its bounded outbound queue fills. Two MiB is well over
        // a Unix socket's send buffer; the old five-second write timeout
        // therefore detached this otherwise-live controller and started the
        // provider's lease-expiry clock.
        thread::sleep(Duration::from_millis(5_500));
        write_frame(
            &mut stream,
            &ControllerToHost::Input {
                data: b"still-alive\n".to_vec(),
            },
        )
        .expect("a slow reader must remain the active controller");

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut echoed = false;
        while Instant::now() < deadline {
            match read_frame::<HostToController>(&mut stream) {
                Ok(HostToController::Output { data, .. })
                    if data
                        .windows(b"echo:still-alive".len())
                        .any(|window| window == b"echo:still-alive") =>
                {
                    echoed = true;
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(
            echoed,
            "provider stopped responding after controller backpressure"
        );

        write_frame(&mut stream, &ControllerToHost::Shutdown).unwrap();
        drop(stream);
        host.join().unwrap();
        assert!(!runtime_dir.exists());
    }

    #[test]
    fn detached_lease_expiry_kills_the_complete_provider_process_group() {
        let root = tempfile::tempdir().unwrap();
        let (runtime_dir, descriptor, credential) = test_runtime(&root, 22);
        let provider = root.path().join("tree-provider.sh");
        fs::write(&provider, b"#!/bin/sh\nsleep 30 &\nwait\n").unwrap();
        fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();
        let host_dir = runtime_dir.clone();
        let host = thread::spawn(move || {
            run_host_with_grace(
                host_dir,
                Duration::from_millis(100),
                Duration::from_millis(150),
            )
            .unwrap()
        });
        let mut stream =
            connect_with_retry(&descriptor.socket_path, Duration::from_secs(3)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let HostToController::Adopted {
            process_group_id: Some(group),
            ..
        } = create_test_process(&mut stream, &descriptor, &credential, &provider)
        else {
            panic!("provider process group was not reported");
        };
        drop(stream);
        host.join().unwrap();
        assert!(!runtime_dir.exists());
        let still_exists = unsafe { libc::kill(-group, 0) } == 0;
        assert!(
            !still_exists,
            "provider process group survived lease cleanup"
        );
    }

    #[test]
    fn project_host_cleanup_is_tombstoned_and_idempotent_for_stale_descriptors() {
        // Resolves the runtime root from the environment, so it has to be
        // serialised against the tests that move it.
        let _env = crate::project::test_support::env_lock();
        let project_id = Uuid::new_v4();
        let runtime_id = Uuid::new_v4();
        let paths = runtime_paths(project_id, 55, runtime_id).unwrap();
        write_private(&paths.credential, b"test-only-credential").unwrap();
        let descriptor = RuntimeDescriptor {
            protocol_version: HOST_PROTOCOL_VERSION,
            project_id,
            pane_id: 55,
            runtime_id,
            instance_id: Uuid::new_v4(),
            owner_uid: unsafe { libc::getuid() },
            controller_generation: 1,
            controller_id: None,
            session_name: format!("missing-{runtime_id}"),
            socket_path: paths.socket.clone(),
            credential_path: paths.credential.clone(),
            created_at_unix_ms: now_unix_ms(),
            codex_instance: None,
        };
        write_descriptor(&paths.descriptor, &descriptor).unwrap();

        assert_eq!(shutdown_project_hosts(project_id).unwrap(), 1);
        assert!(!paths.dir.exists());
        assert_eq!(shutdown_project_hosts(project_id).unwrap(), 0);
        assert!(!project_tombstone(project_id).unwrap().exists());
        let _ = fs::remove_dir_all(project_runtime_root(project_id).unwrap());
    }

    #[test]
    fn pane_cleanup_removes_the_project_directory_only_once_it_is_empty() {
        // The per-pane directory was always removed; the project directory above
        // it never was, so every project that hosted a pane left an empty
        // skeleton behind forever.
        // Serialise against every other test that mutates the environment.
        // Concurrent `setenv` calls race on the environ array itself, so this
        // one racing the HOME/XDG_CONFIG_HOME writers made a registry test read
        // a stale XDG_CONFIG_HOME, conclude the preferred registry was absent,
        // and migrate the legacy file out from under its own assertion.
        let _env = crate::project::test_support::env_lock();
        let root = tempfile::tempdir().unwrap();
        let prev = std::env::var_os("XDG_RUNTIME_DIR");
        std::env::set_var("XDG_RUNTIME_DIR", root.path());

        let project = Uuid::new_v4();
        let project_dir = project_runtime_root(project).unwrap();

        let first = runtime_paths(project, 1, Uuid::new_v4()).unwrap();
        let second = runtime_paths(project, 2, Uuid::new_v4()).unwrap();
        assert!(first.dir.exists() && second.dir.exists());

        let desc = |paths: &RuntimePaths, pane_id: u32| RuntimeDescriptor {
            protocol_version: HOST_PROTOCOL_VERSION,
            project_id: project,
            pane_id,
            runtime_id: Uuid::new_v4(),
            instance_id: Uuid::new_v4(),
            controller_id: Some(Uuid::new_v4()),
            controller_generation: 1,
            owner_uid: unsafe { libc::getuid() },
            created_at_unix_ms: 0,
            codex_instance: None,
            session_name: format!("ph_{pane_id}_test"),
            socket_path: paths.socket.clone(),
            credential_path: paths.credential.clone(),
        };

        // One pane closing must not take the project directory with it — its
        // sibling is still hosted there.
        terminate_tmux_host(&desc(&first, 1)).unwrap();
        assert!(
            !first.dir.exists(),
            "closed pane's directory should be gone"
        );
        assert!(
            project_dir.exists(),
            "project directory must survive while another pane is hosted"
        );

        // A tombstone means cleanup is in flight; the directory has to stay.
        tombstone_project_hosts(project).unwrap();
        terminate_tmux_host(&desc(&second, 2)).unwrap();
        assert!(
            project_dir.exists(),
            "project directory must survive an in-progress tombstone"
        );

        // Clearing the tombstone empties it, and only then is it removed.
        clear_project_host_tombstone(project);
        assert!(
            !project_dir.exists(),
            "empty project directory should be pruned"
        );

        match prev {
            Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }
    }

    /// Adopting a host keeps the login its process started with, so a pane may
    /// adopt only a host on its own: the same instance, and the same sign-in to
    /// it. A host on the Default login, and one from before instances, are the
    /// same file and are adopted as before.
    #[test]
    fn a_pane_adopts_only_a_host_on_its_own_codex_login() {
        let _env = crate::project::test_support::env_lock();
        let root = tempfile::tempdir().unwrap();
        let prev = std::env::var_os("XDG_RUNTIME_DIR");
        std::env::set_var("XDG_RUNTIME_DIR", root.path());

        let project = Uuid::new_v4();
        // The session names belong to no tmux server, so nothing real is
        // signalled.
        let host = |pane_id: u32, login: Option<CodexLogin<'_>>| {
            let runtime_id = Uuid::new_v4();
            let paths = runtime_paths(project, pane_id, runtime_id).unwrap();
            let descriptor = RuntimeDescriptor {
                protocol_version: HOST_PROTOCOL_VERSION,
                project_id: project,
                pane_id,
                runtime_id,
                instance_id: Uuid::new_v4(),
                controller_id: None,
                controller_generation: 1,
                owner_uid: unsafe { libc::getuid() },
                created_at_unix_ms: 0,
                codex_instance: None,
                session_name: host_session_name(pane_id, runtime_id, login),
                socket_path: paths.socket.clone(),
                credential_path: paths.credential.clone(),
            };
            write_descriptor(&paths.descriptor, &descriptor).unwrap();
            paths
        };
        let instance_of = |pane_id| {
            descriptor_for_pane(project, pane_id)
                .unwrap()
                .map(|(_, host)| host.codex_instance)
        };
        let ended = |pane_id, wanted| end_hosts_on_another_login(project, pane_id, wanted).unwrap();
        let on = |instance, sign_in| Some(CodexLogin { instance, sign_in });
        let (one, two) = ("0123456789ab", "ba9876543210");
        let sign_in = "a text that is not to be shown";

        // The Default login: the name and the file it always had.
        let on_default = host(1, None);
        let written: serde_json::Value =
            serde_json::from_slice(&fs::read(&on_default.descriptor).unwrap()).unwrap();
        assert!(written.get("codex_instance").is_none());
        let name = written["session_name"].as_str().unwrap();
        assert_eq!(name.len(), "ph_1_".len() + 8);
        assert_eq!(ended(1, None), 0);
        assert_eq!(instance_of(1), Some(None));

        let on_one = host(2, on(one, sign_in));
        // A host rewrites the file when it is adopted. From an older APAS it
        // knows these fields and no others.
        let known = [
            "protocol_version",
            "project_id",
            "pane_id",
            "runtime_id",
            "instance_id",
            "owner_uid",
            "controller_generation",
            "controller_id",
            "session_name",
            "socket_path",
            "credential_path",
            "created_at_unix_ms",
        ];
        let mut rewritten: serde_json::Map<String, serde_json::Value> =
            serde_json::from_slice(&fs::read(&on_one.descriptor).unwrap()).unwrap();
        rewritten.retain(|field, _| known.contains(&field.as_str()));
        let rewritten = serde_json::to_string(&rewritten).unwrap();
        assert!(!rewritten.contains(sign_in));
        write_private(&on_one.descriptor, rewritten.as_bytes()).unwrap();
        assert_eq!(ended(2, on(one, sign_in)), 0, "a healthy tab was ended");
        assert_eq!(instance_of(2), Some(Some(one.to_string())));

        // Every other combination, and only that pane's host.
        for (running, wanted) in [
            (None, on(one, "A")),
            (on(one, "A"), None),
            (on(one, "A"), on(two, "A")),
            // A signed out and B signed in before the project started.
            (on(one, "A"), on(one, "B")),
        ] {
            host(3, running);
            assert_eq!(ended(3, wanted), 1);
            assert_eq!(instance_of(3), None);
        }
        host(3, on(one, "A"));
        assert_eq!(end_pane_hosts(project, 3).unwrap(), 1);
        assert_eq!(instance_of(3), None);
        assert!(instance_of(1).is_some() && instance_of(2).is_some());

        match prev {
            Some(v) => std::env::set_var("XDG_RUNTIME_DIR", v),
            None => std::env::remove_var("XDG_RUNTIME_DIR"),
        }
    }

    /// A provider in this process's own pane host, as `script`.
    #[cfg(target_os = "linux")]
    fn hosted(dir: &Path, script: &str) -> Arc<HostedProcess> {
        let provider = dir.join("provider");
        fs::write(&provider, format!("#!/bin/bash\n{script}\n")).unwrap();
        fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();
        HostedProcess::spawn(
            Provider::Codex,
            &provider.display().to_string(),
            &dir.display().to_string(),
            &[],
            Uuid::new_v4(),
            false,
            None,
            Uuid::new_v4(),
            7,
        )
        .unwrap()
    }

    #[cfg(target_os = "linux")]
    fn within(limit: Duration, done: impl Fn() -> bool) -> bool {
        let started = Instant::now();
        while !done() {
            if started.elapsed() > limit {
                return false;
            }
            thread::sleep(Duration::from_millis(20));
        }
        true
    }

    #[cfg(target_os = "linux")]
    fn has_exited(process: &HostedProcess) -> bool {
        within(Duration::from_secs(20), || {
            process.lifecycle.lock().unwrap().0 == TerminalLifecycle::Exited
        })
    }

    #[cfg(target_os = "linux")]
    fn process_running(process: &HostedProcess) -> bool {
        provider_group::Process::of(process.process_group_id.unwrap())
            .is_some_and(|provider| provider.running())
    }

    /// A host can live on for days after its provider. By then the number of
    /// the provider's group can be another tab's agent's.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_host_never_signals_a_later_group_with_its_providers_number() {
        let dir = tempfile::tempdir().unwrap();
        let mut process = hosted(dir.path(), "exit 0");
        assert!(has_exited(&process));
        // The reader still holds it for a moment.
        assert!(within(Duration::from_secs(20), || {
            Arc::strong_count(&process) == 1
        }));
        let agent = provider_group::tests::Bystander::started_here("sleep 60");
        let ours = Arc::get_mut(&mut process).unwrap();
        ours.process_group_id = Some(agent.pid());
        let left_behind = ours.left_behind.get_mut().unwrap();
        *left_behind = left_behind
            .take()
            .map(|group| group.renumbered(agent.pid()));

        process.shutdown();

        assert!(!within(Duration::from_millis(300), || !agent.runs()));
    }

    /// What it is for stays: a shutdown ends the provider with everything in
    /// its group, and also what a provider left there when it exited.
    #[test]
    #[cfg(target_os = "linux")]
    fn a_host_ends_its_providers_group_also_after_the_provider_exited() {
        for (exits_first, then) in [
            (true, "exit 0"),
            (false, "trap '' HUP TERM; sleep 60; wait"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let process = hosted(
                dir.path(),
                // It holds no terminal, so the host sees the provider exit.
                &format!(
                    "(trap '' HUP TERM; exec sleep 60) </dev/null >/dev/null 2>&1 & \
                     echo $! > member; {then}"
                ),
            );
            let member = || -> Option<i32> {
                let pid = fs::read_to_string(dir.path().join("member")).ok()?;
                pid.trim().parse().ok()
            };
            assert!(within(Duration::from_secs(20), || member().is_some()));
            let member = provider_group::Process::of(member().unwrap()).unwrap();
            assert!(!exits_first || has_exited(&process));
            assert!(member.running());

            process.shutdown();

            assert!(within(Duration::from_secs(5), || !member.running()));
            assert!(!process_running(&process));
        }
    }

    #[test]
    fn project_stop_wins_against_reboot_detach_and_delayed_adoption() {
        // Resolves the runtime root from the environment, so it has to be
        // serialised against the tests that move it.
        let _env = crate::project::test_support::env_lock();
        let root = tempfile::tempdir().unwrap();
        let (runtime_dir, descriptor, credential) = test_runtime(&root, 56);
        let provider = root.path().join("stop-race-provider.sh");
        fs::write(&provider, b"#!/bin/sh\nsleep 30 &\nwait\n").unwrap();
        fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();
        let host_dir = runtime_dir.clone();
        let host = thread::spawn(move || {
            run_host_with_grace(host_dir, Duration::from_secs(2), Duration::from_secs(2)).unwrap()
        });
        let mut controller =
            connect_with_retry(&descriptor.socket_path, Duration::from_secs(3)).unwrap();
        controller
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let HostToController::Adopted {
            process_group_id: Some(group),
            ..
        } = create_test_process(&mut controller, &descriptor, &credential, &provider)
        else {
            panic!("provider process group was not reported");
        };

        tombstone_project_hosts(descriptor.project_id).unwrap();
        write_frame(&mut controller, &ControllerToHost::Detach { reboot: true }).unwrap();
        drop(controller);
        host.join().unwrap();
        assert!(!runtime_dir.exists());
        assert!(UnixStream::connect(&descriptor.socket_path).is_err());
        assert!(unsafe { libc::kill(-group, 0) } != 0);
        clear_project_host_tombstone(descriptor.project_id);
        let _ = fs::remove_dir_all(project_runtime_root(descriptor.project_id).unwrap());
    }

    fn exercise_controller_replacement(provider_kind: Provider, project_id: Uuid, pane_id: u32) {
        let root = tempfile::tempdir().unwrap();
        let runtime_dir = root.path().join("runtime");
        ensure_private_dir(&runtime_dir).unwrap();
        let provider = root.path().join("fake-provider.sh");
        fs::write(
            &provider,
            b"#!/bin/sh\nprintf 'ready\\n'\nwhile IFS= read -r line; do printf 'echo:%s\\n' \"$line\"; done\n",
        )
        .unwrap();
        fs::set_permissions(&provider, fs::Permissions::from_mode(0o700)).unwrap();

        let credential = "test-credential";
        let credential_path = runtime_dir.join("credential");
        write_private(&credential_path, credential.as_bytes()).unwrap();
        let descriptor_path = runtime_dir.join("runtime.json");
        let descriptor = RuntimeDescriptor {
            protocol_version: HOST_PROTOCOL_VERSION,
            project_id,
            pane_id,
            runtime_id: Uuid::new_v4(),
            instance_id: Uuid::new_v4(),
            owner_uid: unsafe { libc::getuid() },
            controller_generation: 1,
            controller_id: None,
            session_name: "test".to_string(),
            socket_path: runtime_dir.join("c.sock"),
            credential_path,
            created_at_unix_ms: now_unix_ms(),
            codex_instance: None,
        };
        write_descriptor(&descriptor_path, &descriptor).unwrap();
        let host_dir = runtime_dir.clone();
        let host = thread::spawn(move || run_host(host_dir).unwrap());

        let mut first =
            connect_with_retry(&descriptor.socket_path, Duration::from_secs(3)).unwrap();
        first
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write_frame(
            &mut first,
            &ControllerToHost::Create {
                protocol_version: HOST_PROTOCOL_VERSION,
                credential: credential.to_string(),
                project_id: descriptor.project_id,
                pane_id: descriptor.pane_id,
                runtime_id: descriptor.runtime_id,
                controller_id: Uuid::new_v4(),
                controller_generation: 1,
                provider: provider_kind,
                binary_path: provider.to_string_lossy().to_string(),
                cwd: root.path().to_string_lossy().to_string(),
                env: Vec::new(),
                conversation_id: Uuid::new_v4(),
                resume: false,
                initial_prompt: None,
            },
        )
        .unwrap();
        let HostToController::Adopted {
            provider_pid: first_pid,
            process_group_id: first_group,
            instance_id: first_instance,
            ..
        } = read_frame(&mut first).unwrap()
        else {
            panic!("host did not create provider");
        };
        write_frame(
            &mut first,
            &ControllerToHost::Input {
                data: b"hello\n".to_vec(),
            },
        )
        .unwrap();
        let mut highest_seq = 0;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let HostToController::Output { seq, data } = read_frame(&mut first).unwrap() {
                highest_seq = highest_seq.max(seq);
                if String::from_utf8_lossy(&data).contains("hello") {
                    break;
                }
            }
        }
        // Queue output immediately before detaching. Whether the provider
        // writes it just before or just after socket close, the stable ring
        // must replay it to the replacement controller exactly once.
        write_frame(
            &mut first,
            &ControllerToHost::Input {
                data: b"detached-output\n".to_vec(),
            },
        )
        .unwrap();
        write_frame(&mut first, &ControllerToHost::Detach { reboot: true }).unwrap();
        drop(first);

        let mut second =
            connect_with_retry(&descriptor.socket_path, Duration::from_secs(3)).unwrap();
        second
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write_frame(
            &mut second,
            &ControllerToHost::Adopt {
                protocol_version: HOST_PROTOCOL_VERSION,
                credential: credential.to_string(),
                project_id: descriptor.project_id,
                pane_id: descriptor.pane_id,
                runtime_id: descriptor.runtime_id,
                controller_id: Uuid::new_v4(),
                controller_generation: 2,
                acknowledged_seq: Some(highest_seq),
            },
        )
        .unwrap();
        let HostToController::Adopted {
            provider_pid: second_pid,
            process_group_id: second_group,
            instance_id: second_instance,
            current_seq,
            ..
        } = read_frame(&mut second).unwrap()
        else {
            panic!("host did not permit replacement controller");
        };
        assert_eq!(second_pid, first_pid);
        assert_eq!(second_group, first_group);
        assert_eq!(second_instance, first_instance);
        assert!(current_seq >= highest_seq);
        let mut replayed_sequences = std::collections::HashSet::new();
        let mut saw_detached = false;
        let replay_deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < replay_deadline && !saw_detached {
            if let HostToController::Output { seq, data } = read_frame(&mut second).unwrap() {
                assert!(seq > highest_seq, "acknowledged output must not replay");
                assert!(
                    replayed_sequences.insert(seq),
                    "replayed output sequence duplicated"
                );
                saw_detached = String::from_utf8_lossy(&data).contains("detached-output");
            }
        }
        assert!(
            saw_detached,
            "output produced around detach was not replayed"
        );

        write_frame(
            &mut second,
            &ControllerToHost::Resize {
                cols: 132,
                rows: 43,
            },
        )
        .unwrap();
        write_frame(
            &mut second,
            &ControllerToHost::Input {
                data: b"after-adoption\n".to_vec(),
            },
        )
        .unwrap();
        let mut saw_after_adoption = false;
        let input_deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < input_deadline && !saw_after_adoption {
            if let HostToController::Output { seq, data } = read_frame(&mut second).unwrap() {
                assert!(
                    replayed_sequences.insert(seq),
                    "live output sequence duplicated"
                );
                saw_after_adoption = String::from_utf8_lossy(&data).contains("after-adoption");
            }
        }
        assert!(saw_after_adoption, "input stopped working after adoption");
        write_frame(&mut second, &ControllerToHost::Shutdown).unwrap();
        drop(second);
        host.join().unwrap();
    }

    #[test]
    fn claude_process_survives_controller_replacement() {
        exercise_controller_replacement(Provider::Claude, Uuid::new_v4(), 12);
    }

    #[test]
    fn codex_process_survives_controller_replacement() {
        exercise_controller_replacement(Provider::Codex, Uuid::new_v4(), 12);
    }

    #[test]
    fn opencode_process_survives_controller_replacement() {
        exercise_controller_replacement(Provider::Opencode, Uuid::new_v4(), 12);
    }

    #[test]
    fn multiple_panes_adopt_independently_for_one_project() {
        let project_id = Uuid::new_v4();
        thread::scope(|scope| {
            scope.spawn(|| exercise_controller_replacement(Provider::Claude, project_id, 30));
            scope.spawn(|| exercise_controller_replacement(Provider::Codex, project_id, 31));
        });
    }

    /// A Mac's first Reboot to update: hosts the replaced APAS started are
    /// under its old root and are adopted from there, and nothing under that
    /// root is removed for being unreadable.
    #[test]
    fn hosts_under_the_old_macos_root_are_listed_too() {
        let base = tempfile::tempdir().unwrap();
        let project = Uuid::new_v4();
        let root = base.path().join("run/ph").join(short_uuid(project));
        let legacy = base.path().join("tmp/apas/ph").join(short_uuid(project));
        let absent = base.path().join("gone/ph").join(short_uuid(project));
        let write = |dir: &Path, pane_id: u32| {
            let pane_dir = dir.join(format!("{pane_id}-x"));
            ensure_private_dir(&pane_dir).unwrap();
            let descriptor = RuntimeDescriptor {
                protocol_version: HOST_PROTOCOL_VERSION,
                project_id: project,
                pane_id,
                runtime_id: Uuid::new_v4(),
                instance_id: Uuid::new_v4(),
                controller_id: None,
                controller_generation: 1,
                owner_uid: unsafe { libc::getuid() },
                created_at_unix_ms: 0,
                codex_instance: None,
                session_name: format!("ph_{pane_id}_test"),
                socket_path: pane_dir.join("c.sock"),
                credential_path: pane_dir.join("credential"),
            };
            write_descriptor(&pane_dir.join("runtime.json"), &descriptor).unwrap();
            pane_dir
        };
        ensure_private_dir(&root).unwrap();
        ensure_private_dir(&legacy).unwrap();
        write(&root, 1);
        write(&legacy, 2);
        let unreadable = legacy.join("3-x");
        ensure_private_dir(&unreadable).unwrap();
        fs::write(unreadable.join("runtime.json"), b"not json").unwrap();
        fs::set_permissions(
            unreadable.join("runtime.json"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();

        let panes: Vec<u32> =
            list_project_descriptors_in(&root, &[legacy.clone(), absent], project)
                .unwrap()
                .into_iter()
                .map(|(_, descriptor)| descriptor.pane_id)
                .collect();
        assert_eq!(panes, vec![1, 2]);
        assert!(unreadable.exists(), "a legacy root is never tidied");
        // The current root must be readable, as before.
        assert!(list_project_descriptors_in(&base.path().join("none"), &[], project).is_err());
    }

    #[test]
    fn a_socket_path_too_long_for_the_platform_is_refused_by_name() {
        let limit = if cfg!(target_os = "linux") { 108 } else { 104 };
        let fits = PathBuf::from(format!("/{}", "a".repeat(limit - 2)));
        assert!(check_socket_path(&fits).is_ok());
        let too_long = PathBuf::from(format!("/{}", "a".repeat(limit - 1)));
        let error = check_socket_path(&too_long).unwrap_err().to_string();
        assert!(error.contains("longer than this platform's"), "{error}");
    }

    #[test]
    fn a_peer_uid_is_known_on_this_platform() {
        let (left, _right) = UnixStream::pair().unwrap();
        assert_eq!(peer_uid(&left), Some(unsafe { libc::getuid() }));
    }
}
