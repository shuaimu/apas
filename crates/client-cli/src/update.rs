//! Auto-update functionality for the APAS CLI

use anyhow::{Context, Result};
use fs2::FileExt;
use std::env;
use std::fs;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

const REPO_URL: &str = "https://github.com/shuaimu/apas.git";
const CURRENT_VERSION: &str = env!("APAS_VERSION");

/// Snapshot of `current_exe()` taken at process launch (before any
/// binary replacement). Used by `resolve_preferred_apas_executable` so
/// reboots exec a known-good path even after `current_exe()` starts
/// returning an NFS silly-renamed `.nfsXXX` inode.
static LAUNCH_BINARY_PATH: OnceLock<PathBuf> = OnceLock::new();
static PREPARED_RESTART_PATH: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

fn prepared_restart_slot() -> &'static Mutex<Option<PathBuf>> {
    PREPARED_RESTART_PATH.get_or_init(|| Mutex::new(None))
}

/// Capture the exec path at startup. Call this from `main` before any
/// long-running work (and definitely before the daemon could survive
/// long enough for the binary to be replaced underneath it). Only stores
/// the path if it looks like a real on-disk file — `/proc/self/exe`,
/// deleted, and `.nfsXXX` paths are skipped so the existing fallback
/// chain still applies.
pub fn capture_launch_binary_path() {
    if let Ok(path) = env::current_exe() {
        if is_safe_restart_exe(&path) {
            let _ = LAUNCH_BINARY_PATH.set(path);
        }
    }
}

/// Get the path to the source directory (~/.apas/source/)
fn source_dir() -> PathBuf {
    let dir = directories::ProjectDirs::from("", "", "apas")
        .map(|d| d.data_dir().join("source"))
        .unwrap_or_else(|| PathBuf::from("/tmp/apas/source"));
    fs::create_dir_all(&dir).ok();
    dir
}

fn update_lock_path() -> PathBuf {
    source_dir().with_file_name("update.lock")
}

/// Serialize the shared source checkout, Cargo target, and installed binary
/// across every daemon using this NFS home. The lock file is permanent so its
/// inode remains stable while binaries and Git files are atomically replaced.
fn with_update_lock<T>(operation: impl FnOnce() -> Result<T>) -> Result<T> {
    with_update_lock_at(&update_lock_path(), operation)
}

fn with_update_lock_at<T>(path: &Path, operation: impl FnOnce() -> Result<T>) -> Result<T> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(path)?;
    FileExt::lock_exclusive(&lock_file)?;
    let result = operation();
    let unlock_result = FileExt::unlock(&lock_file);
    match (result, unlock_result) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(err), _) => Err(err),
        (Ok(_), Err(err)) => Err(err.into()),
    }
}

/// Parse version string (YY.MM.COMMIT) into comparable tuple
fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    // Format: YY.MM.COMMIT (e.g., 26.01.42)
    let parts: Vec<&str> = v.split('.').collect();
    if parts.len() != 3 {
        return None;
    }
    let yy: u64 = parts[0].parse().ok()?;
    let mm: u64 = parts[1].parse().ok()?;
    let commit: u64 = parts[2].parse().ok()?;
    Some((yy, mm, commit))
}

fn version_at_least(candidate: &str, required: &str) -> bool {
    matches!(
        (parse_version(candidate), parse_version(required)),
        (Some(candidate), Some(required)) if candidate >= required
    )
}

/// Get the path to the current executable as reported by the OS.
fn get_current_exe() -> Option<PathBuf> {
    env::current_exe().ok()
}

fn is_proc_self_exe(path: &Path) -> bool {
    path == Path::new("/proc/self/exe")
}

fn is_deleted_path(path: &Path) -> bool {
    path.to_string_lossy().contains(" (deleted)")
}

/// NFS "silly-rename": when an open file is unlinked on NFS, the client
/// renames it to `.nfsXXXX...` so existing open handles still work. The
/// file keeps existing (so `path.exists()` is true) but it's the *old*
/// inode, not the freshly installed binary. We must treat these as
/// stale or the auto-update path will exec() the binary it just replaced.
fn is_nfs_silly_rename(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.starts_with(".nfs"))
        .unwrap_or(false)
}

fn is_safe_restart_exe(path: &Path) -> bool {
    !is_proc_self_exe(path) && !is_deleted_path(path) && !is_nfs_silly_rename(path) && path.exists()
}

/// Return a usable on-disk executable for the current process.
/// This intentionally excludes /proc/self/exe and deleted inode paths.
fn get_current_on_disk_exe() -> Option<PathBuf> {
    let path = get_current_exe()?;
    if !is_safe_restart_exe(&path) {
        return None;
    }
    Some(path)
}

fn home_installed_exe() -> Option<PathBuf> {
    dirs::home_dir()
        .map(|home| home.join(".local/bin/apas"))
        .filter(|path| path.exists())
}

fn path_installed_exe() -> Option<PathBuf> {
    let path_var = env::var_os("PATH")?;
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join("apas");
        if !is_safe_restart_exe(&candidate) {
            continue;
        }
        return Some(candidate);
    }
    None
}

fn argv0_exe() -> Option<PathBuf> {
    let argv0 = env::args().next()?;
    let path = PathBuf::from(argv0);
    if !path.is_absolute() || !is_safe_restart_exe(&path) {
        return None;
    }
    Some(path)
}

fn default_install_path() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".local/bin/apas"))
}

fn resolve_install_target_exe() -> Option<PathBuf> {
    get_current_on_disk_exe()
        .or_else(home_installed_exe)
        .or_else(path_installed_exe)
        .or_else(argv0_exe)
        .or_else(default_install_path)
}

fn resolve_preferred_apas_executable_from_candidates<'a, I>(
    launch_path: Option<&'a Path>,
    candidates: I,
) -> PathBuf
where
    I: IntoIterator<Item = &'a Path>,
{
    if let Some(path) = launch_path {
        if is_safe_restart_exe(path) {
            return path.to_path_buf();
        }
    }

    candidates
        .into_iter()
        .find(|path| is_safe_restart_exe(path))
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("apas"))
}

/// Resolve the executable path we should restart/spawn.
/// Priority is always real on-disk binaries, never /proc/self/exe.
///
/// The launch-time snapshot wins if it's still on disk — after an
/// atomic binary swap, the original path now points to the *new*
/// binary, while `current_exe()` points to the `.nfsXXX` silly-rename
/// of the old inode. Capturing the path at launch and reusing it is
/// the simplest way to make reboot deterministic.
pub fn resolve_preferred_apas_executable() -> PathBuf {
    let candidates = [
        get_current_on_disk_exe(),
        home_installed_exe(),
        path_installed_exe(),
        argv0_exe(),
    ];
    resolve_preferred_apas_executable_from_candidates(
        LAUNCH_BINARY_PATH.get().map(PathBuf::as_path),
        candidates.iter().filter_map(|path| path.as_deref()),
    )
}

/// Version reported by the installed binary, by running it.
///
/// Deliberately executes it rather than trusting a recorded value: the whole
/// point is to learn about a binary that replaced ours, and only the file
/// itself knows what it is.
pub fn binary_version(path: &Path) -> Option<String> {
    let out = std::process::Command::new(path)
        .arg("--version")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    // `apas --version` prints "apas YY.MM.N".
    let text = String::from_utf8_lossy(&out.stdout);
    text.split_whitespace().nth(1).map(str::to_string)
}

/// Ensure the source repo exists (clone if not, fetch if exists)
/// Returns true if there are new commits available
fn sync_source_repo() -> Option<bool> {
    let src_dir = source_dir();
    let git_dir = src_dir.join(".git");

    if git_dir.exists() {
        // Repo exists, fetch updates
        let status = Command::new("git")
            .args(["fetch", "origin"])
            .current_dir(&src_dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .ok()?;

        if !status.success() {
            return None;
        }

        // Check if there are new commits
        let output = Command::new("git")
            .args(["rev-list", "HEAD..origin/master", "--count"])
            .current_dir(&src_dir)
            .output()
            .ok()?;

        let count: u64 = String::from_utf8_lossy(&output.stdout)
            .trim()
            .parse()
            .unwrap_or(0);

        Some(count > 0)
    } else {
        // Clone the repo
        eprintln!("[Auto-update] First run, cloning source repository...");
        let status = Command::new("git")
            .args(["clone", REPO_URL, src_dir.to_str()?])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .ok()?;

        if status.success() {
            Some(false) // Just cloned, no updates needed
        } else {
            None
        }
    }
}

/// Get the version string from the source repo
fn get_source_version() -> Option<String> {
    let src_dir = source_dir();

    // Get date in YY.MM format
    let output = Command::new("date").args(["+%y.%m"]).output().ok()?;
    let date = String::from_utf8_lossy(&output.stdout).trim().to_string();

    // Get month start timestamp for current month (YYYY-MM-01 00:00:00)
    let output = Command::new("date")
        .args(["+%Y-%m-01 00:00:00"])
        .output()
        .ok()?;
    let month_start = String::from_utf8_lossy(&output.stdout).trim().to_string();

    // Get commit count since month start
    let output = Command::new("git")
        .arg("rev-list")
        .arg("--count")
        .arg(format!("--since={month_start}"))
        .arg("origin/master")
        .current_dir(&src_dir)
        .output()
        .ok()?;

    let commit_count = String::from_utf8_lossy(&output.stdout).trim().to_string();

    Some(format!("{}.{}", date, commit_count))
}

/// Pull updates and build the new binary
fn pull_and_build() -> Result<PathBuf> {
    let src_dir = source_dir();

    // Pull the latest changes
    eprintln!("[Auto-update] Pulling latest changes...");
    let status = Command::new("git")
        .args(["pull", "origin", "master"])
        .current_dir(&src_dir)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;

    if !status.success() {
        // Try to reset and pull again in case of conflicts
        Command::new("git")
            .args(["reset", "--hard", "origin/master"])
            .current_dir(&src_dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?;
    }

    // Build. Prefer a static musl binary on Linux so the rebuilt CLI doesn't
    // depend on this machine's glibc version; fall back to the host libc
    // target if the musl build fails (e.g. the musl C toolchain isn't
    // installed) so a self-update can never leave the user without a binary.
    eprintln!("[Auto-update] Building...");
    if let Some(target) = preferred_build_target() {
        // Best-effort: make sure the target's std library is present.
        let _ = Command::new("rustup")
            .args(["target", "add", &target])
            .current_dir(&src_dir)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let built = Command::new("cargo")
            .args(["build", "--release", "--target", &target, "-p", "apas"])
            .current_dir(&src_dir)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if built {
            return Ok(src_dir.join(format!("target/{target}/release/apas")));
        }
        eprintln!(
            "[Auto-update] musl build failed (is `musl-tools` installed?); \
             falling back to the system libc target."
        );
    }

    let status = Command::new("cargo")
        .args(["build", "--release", "-p", "apas"])
        .current_dir(&src_dir)
        .status()?;

    if !status.success() {
        anyhow::bail!("Failed to build");
    }

    Ok(src_dir.join("target/release/apas"))
}

/// Preferred Cargo `--target` for the self-rebuilt CLI: a static musl target
/// on Linux so the updated `apas` doesn't depend on the build machine's glibc
/// version. `None` means "use the host default target" — non-Linux (macOS has
/// no musl target), or an architecture without a musl target wired up here.
fn preferred_build_target() -> Option<String> {
    if cfg!(target_os = "linux") {
        match std::env::consts::ARCH {
            arch @ ("x86_64" | "aarch64") => Some(format!("{arch}-unknown-linux-musl")),
            _ => None,
        }
    } else {
        None
    }
}

/// Install a new binary by replacing the current one
fn install_binary(new_binary: &PathBuf) -> Result<()> {
    let install_path = resolve_install_target_exe()
        .ok_or_else(|| anyhow::anyhow!("Cannot determine install target path"))?;

    if let Some(parent) = install_path.parent() {
        fs::create_dir_all(parent)?;
    }

    // Backup and replace
    let backup_path = install_path.with_extension("old");
    let had_existing = install_path.exists();
    if had_existing {
        let _ = fs::rename(&install_path, &backup_path);
    }

    if let Err(e) = fs::copy(new_binary, &install_path) {
        // Restore backup
        if had_existing {
            let _ = fs::rename(&backup_path, &install_path);
        }
        anyhow::bail!("Failed to install: {}", e);
    }

    // Cleanup backup
    if had_existing {
        let _ = fs::remove_file(&backup_path);
    }

    Ok(())
}

/// Check for updates and install if available (manual command)
pub async fn check_and_update() -> Result<()> {
    println!("Current version: {}", CURRENT_VERSION);
    println!("Checking for updates...\n");

    // Sync source repo
    match sync_source_repo() {
        Some(has_updates) => {
            if !has_updates {
                // Check version anyway in case we're behind
                let remote_version = get_source_version().unwrap_or_default();
                let current = parse_version(CURRENT_VERSION);
                let remote = parse_version(&remote_version);

                if let (Some(c), Some(r)) = (current, remote) {
                    if r <= c {
                        println!("Already up to date ({})", CURRENT_VERSION);
                        return Ok(());
                    }
                }
            }
        }
        None => {
            anyhow::bail!("Failed to sync source repository");
        }
    }

    // Build and install
    let new_binary = pull_and_build()?;
    install_binary(&new_binary)?;

    // Get new version
    let current_exe = resolve_preferred_apas_executable();
    let output = Command::new(&current_exe).args(["--version"]).output();

    let new_version = output
        .map(|o| {
            let full = String::from_utf8_lossy(&o.stdout).trim().to_string();
            full.strip_prefix("apas ").unwrap_or(&full).to_string()
        })
        .unwrap_or_else(|_| "unknown".to_string());

    println!("\nUpdated! {} -> {}", CURRENT_VERSION, new_version);
    println!("Restart apas to use the new version.");

    Ok(())
}

/// Check if an update is available, returns the new version string if available
pub fn check_for_update_available() -> Option<String> {
    // Sync source repo first
    sync_source_repo()?;

    let current = parse_version(CURRENT_VERSION)?;
    let remote_version_str = get_source_version()?;
    let remote = parse_version(&remote_version_str)?;

    if remote > current {
        Some(remote_version_str)
    } else {
        None
    }
}

/// Whether a changed path can affect the compiled `apas` binary. This is a
/// deny-list: only the web frontend, docs, and CI config are considered
/// irrelevant. Anything else (`*.rs`, `Cargo.toml`/`Cargo.lock`, build
/// scripts, non-doc files under `crates/`, …) is treated as build-relevant
/// so we never run a stale binary after a real code change.
fn is_build_irrelevant_path(path: &str) -> bool {
    let p = path.trim();
    if p.is_empty() {
        return false;
    }
    // Docs anywhere in the tree.
    if p.ends_with(".md") {
        return true;
    }
    // Apps setup embeds the runtime and its lockfile directly in the CLI.
    if p.starts_with("packages/app-host/") {
        return p.starts_with("packages/app-host/test/");
    }
    // Other packages, docs and CI are never linked into the binary.
    const IRRELEVANT_PREFIXES: &[&str] = &["packages/", "docs/", ".github/"];
    if IRRELEVANT_PREFIXES
        .iter()
        .any(|prefix| p.starts_with(prefix))
    {
        return true;
    }
    const IRRELEVANT_EXACT: &[&str] = &[".gitignore", ".gitattributes", "LICENSE"];
    IRRELEVANT_EXACT.iter().any(|name| p == *name)
}

/// Decide whether a set of changed files warrants rebuilding the binary.
/// Rebuilds when the list is empty (unknown scope) or any entry is
/// build-relevant; only skips when every changed file is web/docs/CI.
fn changed_files_need_rebuild(files: &[String]) -> bool {
    files.is_empty() || files.iter().any(|f| !is_build_irrelevant_path(f))
}

/// List files that differ between the built commit (`HEAD`) and the fetched
/// remote (`origin/master`) in the source mirror. `None` on any git error so
/// callers fall back to the safe (rebuild) path.
fn pending_update_changed_files() -> Option<Vec<String>> {
    let src_dir = source_dir();
    let output = Command::new("git")
        .args(["diff", "--name-only", "HEAD..origin/master"])
        .current_dir(&src_dir)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
    )
}

/// Whether the pending update actually requires a `cargo build`. Web-only /
/// docs-only updates (the common case after a frontend deploy) skip the
/// minutes-long rebuild and just re-exec the current binary. Defaults to
/// rebuilding when the change set can't be determined.
fn pending_update_needs_rebuild() -> bool {
    match pending_update_changed_files() {
        Some(files) => changed_files_need_rebuild(&files),
        None => true,
    }
}

/// Check for updates on boot and automatically install + restart if available
/// This function will not return if an update is installed (it exec's the new binary)
pub fn check_and_upgrade_on_boot() {
    eprintln!("[Auto-update] Checking for updates...");

    // Sync source repo (fetch or clone)
    let has_updates = match sync_source_repo() {
        Some(v) => v,
        None => {
            eprintln!("[Auto-update] Failed to sync source repository");
            return;
        }
    };

    if !has_updates {
        // Double-check by comparing versions
        let current = match parse_version(CURRENT_VERSION) {
            Some(v) => v,
            None => {
                eprintln!("[Auto-update] Failed to parse current version");
                return;
            }
        };

        let remote_version_str = match get_source_version() {
            Some(v) => v,
            None => {
                eprintln!("[Auto-update] Failed to get remote version");
                return;
            }
        };

        let remote = match parse_version(&remote_version_str) {
            Some(v) => v,
            None => {
                eprintln!("[Auto-update] Failed to parse remote version");
                return;
            }
        };

        if remote <= current {
            eprintln!("[Auto-update] Already up to date ({})", CURRENT_VERSION);
            return;
        }

        eprintln!(
            "[Auto-update] Update available: {} -> {}",
            CURRENT_VERSION, remote_version_str
        );
    } else {
        eprintln!("[Auto-update] New commits available, updating...");
    }

    // Web/docs-only updates don't change the binary — skip the rebuild and
    // keep booting on the current binary.
    if !pending_update_needs_rebuild() {
        eprintln!("[Auto-update] New commits only touch web/docs — no rebuild needed");
        return;
    }

    // Build and install
    eprintln!("[Auto-update] Installing update...");
    let new_binary = match pull_and_build() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("[Auto-update] Build failed: {}", e);
            return;
        }
    };

    if let Err(e) = install_binary(&new_binary) {
        eprintln!("[Auto-update] Install failed: {}", e);
        return;
    }

    // Restart the process with the same arguments
    eprintln!("[Auto-update] Restarting...");
    restart_self();
}

/// Restart using the preferred on-disk binary (for auto-update).
#[cfg(unix)]
fn restart_self() {
    use std::os::unix::process::CommandExt;

    let args: Vec<String> = env::args().collect();

    let exe = resolve_preferred_apas_executable();

    eprintln!("[Auto-update] Restarting with new binary: {:?}", exe);

    // Clear terminal screen before restart
    print!("\x1B[2J\x1B[H");
    let _ = std::io::Write::flush(&mut std::io::stdout());

    let err = Command::new(&exe).args(&args[1..]).exec();
    eprintln!("[Auto-update] Failed to restart: {}", err);
}

#[cfg(not(unix))]
fn restart_self() {
    eprintln!("[Auto-update] Auto-restart not supported on this platform");
    eprintln!("[Auto-update] Please restart manually to use the new version");
}

/// Complete every fallible update/install step while the current CLI and its
/// pane controllers are still attached. A correlated reboot calls this before
/// writing a handoff marker or setting shutdown; failure therefore leaves the
/// existing process fully operational.
pub fn prepare_cli_restart() -> Result<PathBuf> {
    let executable = with_update_lock(|| {
        if let Some(newer) = check_for_update_available() {
            let installed = resolve_preferred_apas_executable();
            let installed_version = binary_version(&installed);
            if installed_version
                .as_deref()
                .is_some_and(|version| version_at_least(version, &newer))
            {
                // Another host completed this shared-NFS update while this
                // daemon waited for the lock. Reuse it instead of rebuilding
                // and replacing the same binary again.
                eprintln!(
                    "[Restart] Shared install already provides version {}; reusing it",
                    installed_version.as_deref().unwrap_or(&newer)
                );
            } else if pending_update_needs_rebuild() {
                eprintln!(
                    "[Restart] Newer git version detected ({} > {}), preparing update while panes stay attached...",
                    newer, CURRENT_VERSION
                );
                let binary = pull_and_build()?;
                install_binary(&binary)?;
            } else {
                eprintln!(
                    "[Restart] Version {} only changes web/docs; validating the current binary",
                    newer
                );
            }
        }

        let executable = resolve_preferred_apas_executable();
        let metadata = fs::metadata(&executable).with_context(|| {
            format!(
                "prepared executable {} is unavailable",
                executable.display()
            )
        })?;
        if !metadata.is_file() || metadata.len() == 0 {
            anyhow::bail!("prepared executable {} is invalid", executable.display());
        }
        let status = Command::new(&executable)
            .arg("--version")
            .status()
            .with_context(|| format!("validate prepared executable {}", executable.display()))?;
        if !status.success() {
            anyhow::bail!("prepared executable failed its version probe");
        }
        Ok(executable)
    })?;
    *prepared_restart_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(executable.clone());
    Ok(executable)
}

/// Restart the CLI process (public, can be called from other modules)
/// This function will not return on success (it exec's the new binary)
#[cfg(unix)]
pub fn restart_cli() {
    use std::os::unix::process::CommandExt;

    let args: Vec<String> = env::args().collect();

    let prepared = prepared_restart_slot()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take();

    if prepared.is_none() {
        if let Some(newer) = check_for_update_available() {
            if pending_update_needs_rebuild() {
                eprintln!(
                    "[Restart] Newer git version detected ({} > {}), updating before reboot...",
                    newer, CURRENT_VERSION
                );
                match pull_and_build().and_then(|binary| install_binary(&binary)) {
                    Ok(()) => {
                        eprintln!("[Restart] Update installed, rebooting into {}", newer);
                    }
                    Err(err) => {
                        eprintln!(
                        "[Restart] Update before reboot failed ({}), continuing with installed binary",
                        err
                    );
                    }
                }
            } else {
                // New commits exist ({newer}) but none touch the binary (web/docs
                // only) — skip the multi-minute cargo build and just re-exec.
                eprintln!(
                    "[Restart] Version {} available but only changes web/docs — skipping rebuild, restarting current binary",
                    newer
                );
            }
        }
    }

    let exe = prepared.unwrap_or_else(resolve_preferred_apas_executable);

    // Clear terminal screen and show countdown
    print!("\x1B[2J\x1B[H");
    let _ = std::io::Write::flush(&mut std::io::stdout());

    for i in (1..=3).rev() {
        println!("[Restart] Restarting in {}...", i);
        std::thread::sleep(std::time::Duration::from_secs(1));
    }
    println!("[Restart] Restarting now...");

    // exec() replaces the current process - this function won't return on success
    let err = Command::new(&exe).args(&args[1..]).exec();

    // If we get here, exec failed
    if let Some(marker_path) = env::var_os("APAS_REBOOT_HANDOFF") {
        // The old image is still alive but its hosted controllers have
        // already detached. Do not leave a stale marker that a later manual
        // start could mistake for this failed replacement attempt. The pane
        // hosts retain their bounded reboot lease for recovery.
        let _ = fs::remove_file(marker_path);
        env::remove_var("APAS_REBOOT_HANDOFF");
    }
    eprintln!("[Restart] Failed to restart: {}", err);
    eprintln!("[Restart] Executable: {:?}", exe);
    eprintln!("[Restart] Please restart manually.");
}

#[cfg(not(unix))]
pub fn restart_cli() {
    eprintln!("[Restart] Auto-restart not supported on this platform");
    eprintln!("[Restart] Please restart manually");
}

#[cfg(test)]
mod tests {

    /// The decision a requested restart makes: whether the version waiting in
    /// the source repo is actually newer than the one running. Nothing acts on
    /// this unattended any more, but a wrong answer still downgrades the
    /// machine whose restart was asked for.
    #[test]
    fn version_ordering_drives_a_requested_restart() {
        let newer = |a: &str, b: &str| match (parse_version(a), parse_version(b)) {
            (Some(x), Some(y)) => x > y,
            _ => false,
        };

        assert!(newer("26.08.18", "26.08.17"), "later commit is newer");
        assert!(newer("26.09.1", "26.08.99"), "later month wins over commit");
        assert!(newer("27.01.0", "26.12.99"), "later year wins over month");

        // Equal is not an update: a restart still replaces the process, but it
        // must not report that it is bringing a new version.
        assert!(!newer("26.08.18", "26.08.18"));

        // Older must NOT restart. An accidental downgrade across a cluster
        // sharing one NFS home would be very hard to unpick.
        assert!(!newer("26.08.17", "26.08.18"));
        assert!(!newer("26.07.99", "26.08.1"));

        // Unparseable on either side means "do not gamble".
        assert!(!newer("weird", "26.08.18"));
        assert!(!newer("26.08.18", "weird"));
        assert!(!newer("26.08", "26.08.18"), "wrong arity is unparseable");
    }

    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use tempfile::tempdir;

    #[test]
    fn version_at_least_requires_parseable_ordered_versions() {
        assert!(version_at_least("26.08.119", "26.08.119"));
        assert!(version_at_least("26.09.1", "26.08.119"));
        assert!(!version_at_least("26.08.118", "26.08.119"));
        assert!(!version_at_least("development", "26.08.119"));
    }

    #[test]
    fn update_lock_serializes_concurrent_preparations() {
        let dir = tempfile::tempdir().expect("temp update lock dir");
        let lock_path = dir.path().join("update.lock");
        let barrier = Arc::new(Barrier::new(8));
        let active = Arc::new(AtomicUsize::new(0));
        let entries = Arc::new(AtomicUsize::new(0));
        let mut workers = Vec::new();

        for _ in 0..8 {
            let lock_path = lock_path.clone();
            let barrier = Arc::clone(&barrier);
            let active = Arc::clone(&active);
            let entries = Arc::clone(&entries);
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                with_update_lock_at(&lock_path, || {
                    assert_eq!(active.fetch_add(1, Ordering::SeqCst), 0);
                    entries.fetch_add(1, Ordering::SeqCst);
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    assert_eq!(active.fetch_sub(1, Ordering::SeqCst), 1);
                    Ok(())
                })
                .expect("serialized update lock");
            }));
        }
        for worker in workers {
            worker.join().expect("update worker");
        }
        assert_eq!(entries.load(Ordering::SeqCst), 8);
    }

    fn touch(path: &Path) {
        fs::write(path, b"apas").unwrap();
    }

    #[test]
    fn build_irrelevant_paths_are_web_and_docs_only() {
        // Web frontend, docs, and CI never link into the binary.
        assert!(is_build_irrelevant_path("packages/web/src/lib/store.ts"));
        assert!(is_build_irrelevant_path("packages/web/package.json"));
        assert!(is_build_irrelevant_path(
            "packages/app-host/test/browser.mjs"
        ));
        assert!(!is_build_irrelevant_path("packages/app-host/host.mjs"));
        assert!(!is_build_irrelevant_path(
            "packages/app-host/package-lock.json"
        ));
        assert!(is_build_irrelevant_path("README.md"));
        assert!(is_build_irrelevant_path("AGENTS.md"));
        assert!(is_build_irrelevant_path("docs/architecture.md"));
        assert!(is_build_irrelevant_path(".github/workflows/ci.yml"));
        assert!(is_build_irrelevant_path("LICENSE"));

        // Anything that can affect the compiled binary is build-relevant.
        assert!(!is_build_irrelevant_path("crates/client-cli/src/update.rs"));
        assert!(!is_build_irrelevant_path("crates/shared/src/messages.rs"));
        assert!(!is_build_irrelevant_path("Cargo.toml"));
        assert!(!is_build_irrelevant_path("Cargo.lock"));
        assert!(!is_build_irrelevant_path("crates/server/build.rs"));
    }

    #[test]
    fn rebuild_skipped_only_when_every_change_is_irrelevant() {
        // The exact scenario that stalled a reboot: web + docs only.
        assert!(!changed_files_need_rebuild(&[
            "packages/web/src/lib/store.ts".to_string(),
            "AGENTS.md".to_string(),
        ]));
        // A single Rust change forces a rebuild.
        assert!(changed_files_need_rebuild(&[
            "crates/client-cli/src/update.rs".to_string()
        ]));
        // Mixed web + Rust still rebuilds.
        assert!(changed_files_need_rebuild(&[
            "packages/web/x.ts".to_string(),
            "crates/server/src/main.rs".to_string(),
        ]));
        // Empty / unknown change set defaults to the safe rebuild path.
        assert!(changed_files_need_rebuild(&[]));
    }

    #[test]
    fn is_nfs_silly_rename_matches_nfs_prefix() {
        assert!(is_nfs_silly_rename(Path::new(
            "/home/users/shuai/.local/bin/.nfs0000000001e8ab86000001f5"
        )));
        assert!(is_nfs_silly_rename(Path::new(".nfs1234")));
    }

    #[test]
    fn is_nfs_silly_rename_rejects_normal_paths() {
        assert!(!is_nfs_silly_rename(Path::new(
            "/home/users/shuai/.local/bin/apas"
        )));
        assert!(!is_nfs_silly_rename(Path::new("apas")));
        assert!(!is_nfs_silly_rename(Path::new("/usr/bin/apas")));
        // Hidden dotfiles that aren't NFS ghosts should not match.
        assert!(!is_nfs_silly_rename(Path::new("/home/user/.bashrc")));
        assert!(!is_nfs_silly_rename(Path::new("/home/user/.config/apas")));
    }

    #[test]
    fn resolve_preferred_apas_executable_prefers_safe_launch_path() {
        let dir = tempdir().unwrap();
        let launch = dir.path().join("launch-apas");
        let installed = dir.path().join("installed-apas");
        touch(&launch);
        touch(&installed);

        let resolved =
            resolve_preferred_apas_executable_from_candidates(Some(&launch), [installed.as_path()]);

        assert_eq!(resolved, launch);
    }

    #[test]
    fn resolve_preferred_apas_executable_rejects_unsafe_launch_paths() {
        let dir = tempdir().unwrap();
        let installed = dir.path().join("installed-apas");
        let deleted = dir.path().join("apas (deleted)");
        let nfs = dir.path().join(".nfs0000000001e8ab86000001f5");
        touch(&installed);
        touch(&deleted);
        touch(&nfs);

        for launch in [
            Path::new("/proc/self/exe"),
            deleted.as_path(),
            nfs.as_path(),
        ] {
            let resolved = resolve_preferred_apas_executable_from_candidates(
                Some(launch),
                [installed.as_path()],
            );
            assert_eq!(resolved, installed);
        }
    }

    #[test]
    fn resolve_preferred_apas_executable_skips_unsafe_candidates() {
        let dir = tempdir().unwrap();
        let installed = dir.path().join("installed-apas");
        let deleted = dir.path().join("apas (deleted)");
        let nfs = dir.path().join(".nfs0000000001e8ab86000001f5");
        touch(&installed);
        touch(&deleted);
        touch(&nfs);

        let resolved = resolve_preferred_apas_executable_from_candidates(
            None,
            [
                Path::new("/proc/self/exe"),
                deleted.as_path(),
                nfs.as_path(),
                installed.as_path(),
            ],
        );

        assert_eq!(resolved, installed);
    }

    #[test]
    fn resolve_preferred_apas_executable_falls_back_to_plain_apas_without_safe_candidates() {
        let dir = tempdir().unwrap();
        let deleted = dir.path().join("apas (deleted)");
        let nfs = dir.path().join(".nfs0000000001e8ab86000001f5");
        touch(&deleted);
        touch(&nfs);

        let resolved = resolve_preferred_apas_executable_from_candidates(
            None,
            [
                Path::new("/proc/self/exe"),
                deleted.as_path(),
                nfs.as_path(),
            ],
        );

        assert_eq!(resolved, PathBuf::from("apas"));
    }
}
