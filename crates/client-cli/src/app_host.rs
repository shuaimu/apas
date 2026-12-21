//! Optional self-hosted app builder. Only 'apps setup' installs dependencies.
//! A foreground process, never launched by project registration or the daemon.
use crate::{config::Config, host_storage, project_join::http_base, Cli, DEFAULT_SERVER};
use anyhow::{ensure, Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use fs2::FileExt;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, OpenOptions},
    io::{IsTerminal, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use uuid::Uuid;

#[derive(Debug, Args)]
pub struct Options {
    #[command(subcommand)]
    action: Option<Action>,
    /// Private directory on local disk for runtime, apps, SQLite data and releases
    #[arg(long, global = true, value_name = "DIR")]
    home: Option<PathBuf>,
    /// Display name in Apps (defaults to hostname)
    #[arg(long)]
    name: Option<String>,
    /// Private JSON file with model and GitHub connections (mode 0600)
    #[arg(long)]
    connections: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Install the pinned builder dependencies and sandboxed Chromium (requires Node 24+ and npm)
    Setup,
    /// Store a model key or GitHub token locally. Paste when prompted, or pipe it on stdin.
    Connect {
        #[arg(value_enum)]
        provider: Provider,
        /// Provider model identifier (required except for GitHub)
        #[arg(long)]
        model: Option<String>,
        /// Connection name (defaults to the provider)
        #[arg(long)]
        id: Option<String>,
        /// Authorized GitHub owner/repository. Repeat to allow multiple destinations.
        #[arg(long = "repo", value_name = "OWNER/REPO")]
        repos: Vec<String>,
        /// Local model URL (loopback /v1/chat/completions endpoint)
        #[arg(long)]
        url: Option<String>,
    },
    /// Remove a locally saved connection by name
    Disconnect { id: String },
}

#[derive(Debug, Clone, Copy, ValueEnum, PartialEq)]
enum Provider {
    Openai,
    Anthropic,
    Local,
    Github,
}

fn read_key() -> Result<String> {
    let mut value = String::new();
    if std::io::stdin().is_terminal() {
        use crossterm::event::{read, Event, KeyCode, KeyEventKind, KeyModifiers};
        use crossterm::terminal::{disable_raw_mode, enable_raw_mode};
        struct Restore;
        impl Drop for Restore {
            fn drop(&mut self) {
                let _ = disable_raw_mode();
                eprintln!();
            }
        }
        eprint!("Paste the provider key or token (hidden) and press Enter: ");
        enable_raw_mode()?;
        let _restore = Restore;
        loop {
            match read()? {
                Event::Paste(text) => value.push_str(&text),
                Event::Key(key) if key.kind == KeyEventKind::Press => match key.code {
                    KeyCode::Enter => break,
                    KeyCode::Esc => anyhow::bail!("Cancelled"),
                    KeyCode::Char('c' | 'd') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        anyhow::bail!("Cancelled")
                    }
                    KeyCode::Char(c) => value.push(c),
                    KeyCode::Backspace => {
                        value.pop();
                    }
                    _ => {}
                },
                _ => {}
            }
            ensure!(value.len() <= 8192, "Key is too long");
        }
    } else {
        std::io::stdin().take(8194).read_to_string(&mut value)?;
    }
    let key = value.trim();
    ensure!(
        !key.is_empty() && key.len() <= 8192 && key.bytes().all(|b| b.is_ascii_graphic()),
        "Expected one non-empty provider key or token on stdin"
    );
    Ok(key.to_owned())
}

fn connection_edit(action: Option<&Action>) -> Result<Option<Value>> {
    match action {
        Some(Action::Disconnect { id }) => Ok(Some(json!({"remove":id}))),
        Some(Action::Connect {
            provider,
            model,
            id,
            repos,
            url,
        }) => {
            let api = provider.to_possible_value().unwrap();
            let name = api.get_name();
            if *provider == Provider::Github {
                ensure!(
                    !repos.is_empty() && model.is_none() && id.is_none() && url.is_none(),
                    "Use apas apps connect github --repo OWNER/REPO"
                );
                return Ok(Some(
                    json!({"github":{"repositories":repos,"token":read_key()?}}),
                ));
            }
            ensure!(
                model.as_ref().is_some_and(|s| !s.trim().is_empty())
                    && repos.is_empty()
                    && (*provider == Provider::Local || url.is_none()),
                "Specify --model MODEL for the chosen provider. Only local accepts --url"
            );
            let key = if *provider == Provider::Local {
                None
            } else {
                Some(read_key()?)
            };
            Ok(Some(
                json!({"model":{"api":name,"model":model,"id":id.as_deref().unwrap_or(name),"key":key,"url":url}}),
            ))
        }
        _ => Ok(None),
    }
}

// Keep the embedded distribution explicit. Never include local settings, node_modules,
// build output, user apps, or test fixtures from a contributor's checkout.
macro_rules! runtime_files {
    ($($file:literal),+ $(,)?) => {
        &[$(($file, include_bytes!(concat!("../../../packages/app-host/", $file)) as &[u8])),+]
    };
}
const RUNTIME: &[(&str, &[u8])] = runtime_files![
    "package.json",
    "package-lock.json",
    "host.mjs",
    "store.mjs",
    "builder.mjs",
    "providers.mjs",
    "compile.mjs",
    "verify.mjs",
    "delivery.mjs",
    "server.mjs",
    "feedback.mjs",
    "preview.mjs",
];

fn home(options: &Options, config: &Config) -> Result<PathBuf> {
    let dir = match options
        .home
        .clone()
        .or_else(|| std::env::var_os("APAS_APPS_HOME").map(PathBuf::from))
    {
        Some(dir) => dir,
        None => match host_storage::durable_user_root() {
            Some(dir) => dir.join("apps"),
            None => Config::config_dir()?
                .join("apps")
                .join(config.daemon.resolved_machine_id().to_string()),
        },
    };
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)?;
    let meta = fs::symlink_metadata(&dir)?;
    ensure!(
        meta.is_dir() && meta.mode() & 0o077 == 0 && meta.uid() == unsafe { libc::getuid() },
        "Use a private, owner-only Apps directory on local disk (--home DIR)"
    );
    let dir = dir.canonicalize()?;
    #[cfg(target_os = "linux")]
    {
        // Avoid executing node_modules or keeping SQLite and private keys
        // in the shared home directory on a cluster.
        use std::os::unix::ffi::OsStrExt;
        let path = std::ffi::CString::new(dir.as_os_str().as_bytes())?;
        let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
        // SAFETY: path lives through the call, and only a successful statfs
        // initializes the structure read below.
        if unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let kind = unsafe { stat.assume_init() }.f_type as u32;
        // NFS, CIFS, SMB2 and SMB.
        ensure!(
            !matches!(kind, 0x6969 | 0xff534d42 | 0xfe534d42 | 0x517b),
            "Apps requires local storage. Set APAS_APPS_HOME to a private directory on local disk"
        );
    }
    Ok(dir)
}

fn distribution(dir: &Path) -> PathBuf {
    let mut hash = Sha256::new();
    for (name, bytes) in RUNTIME {
        hash.update(name);
        hash.update(bytes);
    }
    dir.join(format!("runtime-{:x}", hash.finalize()))
}

// A machine can run more than one Apps home. Deep links and reconnects
// must keep targeting the same data even if a machine is renamed.
fn host_id(dir: &Path) -> Result<Uuid> {
    let path = dir.join("host-id");
    if !path.try_exists()? {
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(tmp, "{}", Uuid::new_v4())?;
        tmp.as_file().sync_all()?;
        // A first connect may race the first foreground host. Both must
        // read the winner's complete id.
        if let Err(error) = tmp.persist_noclobber(&path) {
            if error.error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(error.into());
            }
        }
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.is_file() && meta.len() <= 64, "Invalid Apps host-id");
    let mut raw = String::new();
    file.read_to_string(&mut raw)?;
    let id = Uuid::parse_str(raw.trim()).context("Invalid Apps host-id")?;
    ensure!(!id.is_nil(), "Invalid Apps host-id");
    Ok(id)
}

fn node() -> Result<()> {
    let available = Command::new("node")
        .args([
            "-e",
            "process.exit(Number(process.versions.node.split('.')[0]) >= 24 ? 0 : 1)",
        ])
        .env_remove("NODE_OPTIONS")
        .status()
        .context("Apps requires Node.js 24 or later")?;
    ensure!(available.success(), "Apps requires Node.js 24 or later");
    Ok(())
}

fn setup(dir: &Path, runtime: &Path) -> Result<()> {
    if !runtime.is_dir() {
        let staging = tempfile::Builder::new()
            .prefix(".install-")
            .tempdir_in(dir)?;
        for (name, bytes) in RUNTIME {
            fs::write(staging.path().join(name), bytes)?;
        }
        let installed = Command::new("npm")
            .current_dir(staging.path())
            .args(["ci", "--ignore-scripts", "--no-fund", "--no-audit"])
            .env_remove("NODE_OPTIONS")
            .env_remove("APAS_TOKEN")
            .status()
            .context("Install npm to set up Apps")?;
        ensure!(
            installed.success(),
            "Could not install the pinned Apps dependencies"
        );
        fs::rename(staging.path(), runtime)?;
    }
    let installed = Command::new("node")
        .current_dir(runtime)
        .args([
            "node_modules/playwright/cli.js",
            "install",
            "chromium",
            "--only-shell",
        ])
        .env_remove("NODE_OPTIONS")
        .env_remove("APAS_TOKEN")
        .status()?;
    ensure!(installed.success(), "Could not install Chromium for Apps");
    println!(
        "Apps installed in {}. Start with apas apps using the same home directory.",
        dir.display()
    );
    Ok(())
}

fn validated_server(server: &str) -> Result<String> {
    let url = reqwest::Url::parse(&http_base(server)).context("Invalid APAS URL")?;
    let local = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
            && url.path() == "/"
            && (url.scheme() == "https" || (url.scheme() == "http" && local)),
        "Use a secure APAS origin (wss:// or https://), or loopback for development"
    );
    Ok(url.origin().ascii_serialization())
}

pub fn run(cli: &Cli, options: &Options) -> Result<()> {
    ensure!(
        !cli.offline && !cli.remote && !cli.attach && !cli.headless && !cli.hybrid,
        "Omit project runtime flags when using Apps"
    );
    let config = Config::load()?;
    let dir = home(options, &config)?;
    let runtime = distribution(&dir);
    node()?;
    if matches!(options.action, Some(Action::Setup)) {
        return setup(&dir, &runtime);
    }
    ensure!(
        runtime.join("host.mjs").is_file(),
        "Run apas apps setup for this CLI version first"
    );
    let name = options.name.clone().unwrap_or_else(|| {
        hostname::get()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned()
    });
    ensure!(
        !name.trim().is_empty() && name.len() <= 120 && !name.chars().any(char::is_control),
        "Use a short machine name without control characters"
    );
    let server = validated_server(
        cli.server
            .as_deref()
            .or(config.remote.server.as_deref())
            .unwrap_or(DEFAULT_SERVER),
    )?;
    let configured = config.remote.server.as_deref().unwrap_or(DEFAULT_SERVER);
    let token = cli
        .token
        .clone()
        .or_else(|| std::env::var("APAS_TOKEN").ok())
        .or_else(|| {
            (validated_server(configured).ok().as_ref() == Some(&server))
                .then_some(config.remote.token)
                .flatten()
        })
        .filter(|s| !s.trim().is_empty())
        .context("Sign in with apas login or supply APAS_TOKEN")?;
    // Connection edits replace a single private file atomically. Serialize
    // editors separately so a key rotation doesn't stop local deployments.
    let editing = options.action.is_some();
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .custom_flags(libc::O_NOFOLLOW)
        .mode(0o600)
        .open(dir.join(if editing {
            "connections.lock"
        } else {
            "host.lock"
        }))?;
    lock.try_lock_exclusive().context(if editing {
        "Another connection edit is in progress"
    } else {
        "Another Apps host is using this directory"
    })?;

    ensure!(
        options.connections.is_none() || options.action.is_none(),
        "Local connection edits apply to the signed-in account. Omit --connections"
    );
    let host = host_id(&dir)?;
    let edit = connection_edit(options.action.as_ref())?;
    let mut node = Command::new("node");
    node.arg(runtime.join("host.mjs"))
        .env_remove("NODE_OPTIONS")
        .env_remove("APAS_TOKEN")
        .stdin(Stdio::piped());
    // Share the lock with Node until it finishes draining in-flight saves
    // and deliveries, including when the CLI is killed before the host.
    use std::os::{fd::AsRawFd, unix::process::CommandExt};
    let fd = lock.as_raw_fd();
    // SAFETY: fd is open through spawn. Only async-signal-safe fcntl is
    // performed between fork and exec, in the child's private fd table.
    unsafe {
        node.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let mut child = node.spawn()?;
    // No bearer token on argv, the WS URL, or in installed files. EOF also
    // tells the foreground host to stop if its CLI parent is terminated.
    let mut pipe = child.stdin.take().context("Missing app host pipe")?;
    let boot = serde_json::json!({"dir":dir,"name":name,"server":server,"token":token,
        "connections":options.connections,"edit":edit,"host":host});
    writeln!(pipe, "{boot}")?;
    let status = child.wait()?;
    ensure!(status.success(), "Apps host stopped ({status})");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_origin_or_loopback_only() {
        assert_eq!(
            validated_server("wss://example.org/").unwrap(),
            "https://example.org"
        );
        assert_eq!(
            validated_server("ws://127.0.0.1:8080").unwrap(),
            "http://127.0.0.1:8080"
        );
        for bad in [
            "ws://example.org",
            "http://localhost.example.org",
            "https://user:pass@example.org",
            "https://example.org/foo",
            "https://example.org/?key=secret",
        ] {
            assert!(validated_server(bad).is_err());
        }
    }

    #[test]
    fn host_identity_is_per_storage_directory_and_survives_restart() {
        let one = tempfile::tempdir().unwrap();
        let two = tempfile::tempdir().unwrap();
        let id = host_id(one.path()).unwrap();
        assert_eq!(host_id(one.path()).unwrap(), id);
        assert_ne!(host_id(two.path()).unwrap(), id);
        fs::write(one.path().join("host-id"), b"broken").unwrap();
        assert!(host_id(one.path()).is_err());
    }

    #[test]
    fn refuses_shared_and_symlinked_homes() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("private");
        let mut options = Options {
            action: None,
            home: Some(path.clone()),
            name: None,
            connections: None,
        };
        let cfg = Config::default();
        assert!(home(&options, &cfg).is_ok());
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        options.home = Some(link);
        assert!(home(&options, &cfg).is_err());
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        options.home = Some(path);
        assert!(home(&options, &cfg).is_err());
    }
}
