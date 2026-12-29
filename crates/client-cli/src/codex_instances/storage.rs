//! Where this machine keeps its Codex instances (Decision 1 of the design).
//!
//! ```text
//! <root>/                     0700
//!   instances.json            0600   the list
//!   instances.lock            0600   held while the list changes
//!   <id>/                     0700
//!     home/                   0700   CODEX_HOME, with the login in auth.json
//!     sqlite/                 0700   CODEX_SQLITE_HOME
//!     usage.json              0600   the last usage limits
//! ```
//!
//! `auth.json` is never opened here. Whether it exists is all this needs to
//! know, and removing it needs no look inside either.

use std::collections::HashSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use shared::{
    is_codex_instance_id, normalize_codex_instance_name, CodexAccountLabel, UsageLimits,
    CODEX_INSTANCES_MAX,
};
use uuid::Uuid;

use super::CodexInstancePaths;

pub(super) const ROOT: &str = "codex";
const LIST: &str = "instances.json";
const LOCK: &str = "instances.lock";
/// A directory still being filled, and one being removed. Only a daemon that
/// ended half-way leaves one, and the next one removes it.
const ADDING: &str = ".adding-";
const DELETING: &str = ".deleting-";
const WRITING: &str = ".writing-";

/// The settings a new instance starts with. The first keeps the login in the
/// instance's own directory, where a sign-out can remove it, and out of the
/// owner's keyring. The second keeps Codex from leaving a background server
/// behind that still holds the login after a sign-out.
const CONFIG: &str = r#"cli_auth_credentials_store = "file"

[features]
daemon_auto_start = false
"#;

/// One instance in the list. It has no `Debug`, because it holds a name and an
/// email, which no log line may contain.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Record {
    pub id: String,
    pub name: String,
    pub created_at: String,
    /// The APAS account that signed in. Absent when signed out, and for a
    /// login that appeared without APAS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in_by: Option<Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signed_in_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<CodexAccountLabel>,
    /// What [`super::TabLease::sign_in`] says of this login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sign_in: Option<String>,
}

impl Record {
    /// A signed-out instance.
    pub fn new(id: String, name: String) -> Self {
        Self {
            id,
            name,
            created_at: super::now(),
            signed_in_by: None,
            signed_in_at: None,
            account: None,
            sign_in: None,
        }
    }

    /// Nothing about the login that is gone.
    pub fn forget_login(&mut self) {
        self.signed_in_by = None;
        self.signed_in_at = None;
        self.account = None;
        self.sign_in = None;
    }
}

/// Random, so that no two sign-ins have the same and it tells nothing.
pub(super) fn new_sign_in() -> String {
    Uuid::new_v4().simple().to_string()
}

#[derive(Default, Serialize, Deserialize)]
struct List {
    instances: Vec<Record>,
}

/// Why this machine cannot keep instances.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unavailable {
    /// No private directory on a local disk.
    NoPrivateStorage,
    /// The directory exists but is a link, or open to other users.
    NotPrivate,
    /// The list cannot be read. It is left as it is.
    Unreadable,
}

/// Why the list did not change.
pub(super) enum ChangeError {
    /// Told to the person who asked, as it is.
    Refused(String),
    Io(ErrorKind),
}

impl From<io::Error> for ChangeError {
    // The kind alone: some errors carry a path or a value.
    fn from(error: io::Error) -> Self {
        Self::Io(error.kind())
    }
}

/// The root directory, canonical. It is created with the first instance.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Storage {
    root: PathBuf,
}

impl Storage {
    /// This user's root on this machine.
    #[cfg(not(test))]
    pub fn for_this_machine() -> Result<Self, Unavailable> {
        // A run with a configuration directory of its own must not touch this
        // user's real state, and least of all sign its logins out because
        // another server does not know the people who signed in.
        let durable = std::env::var_os("APAS_CONFIG_DIR")
            .is_none()
            .then(crate::host_storage::durable_user_root)
            .flatten();
        Self::select(
            durable,
            crate::config::Config::config_dir().ok(),
            crate::host_storage::on_local_disk,
        )
    }

    /// `durable` when the machine is provisioned, otherwise `config_dir` when
    /// it is on a local disk. Never a shared home: two machines would refresh
    /// one login's tokens. Never `/var/tmp`, which the system cleans.
    pub fn select(
        durable: Option<PathBuf>,
        config_dir: Option<PathBuf>,
        on_local_disk: impl Fn(&Path) -> io::Result<bool>,
    ) -> Result<Self, Unavailable> {
        let parent = durable
            .or_else(|| config_dir.filter(|dir| on_local_disk(dir).unwrap_or(false)))
            .and_then(|dir| dir.canonicalize().ok())
            .ok_or(Unavailable::NoPrivateStorage)?;
        // Canonical, because Codex reports canonical paths and the
        // conversation lookup compares them.
        let storage = Self {
            root: parent.join(ROOT),
        };
        match check_private(&storage.root) {
            Ok(()) => Ok(storage),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(storage),
            Err(_) => Err(Unavailable::NotPrivate),
        }
    }

    pub fn dir(&self, id: &str) -> InstanceDir {
        // An id from the wire reaches a path only through the list, which
        // holds nothing else.
        debug_assert!(is_codex_instance_id(id));
        InstanceDir(self.root.join(id))
    }

    pub fn list(&self) -> Result<Vec<Record>, Unavailable> {
        self.read_list().map_err(|_| Unavailable::Unreadable)
    }

    fn read_list(&self) -> io::Result<Vec<Record>> {
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(self.root.join(LIST));
        let mut file = match file {
            Ok(file) => file,
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        let mut raw = String::new();
        file.read_to_string(&mut raw)?;
        // Not the parser's own error, which can quote a name.
        let invalid = || io::Error::from(ErrorKind::InvalidData);
        let list: List = serde_json::from_str(&raw).map_err(|_| invalid())?;
        let mut seen = HashSet::new();
        let valid = list
            .instances
            .iter()
            .all(|record| is_codex_instance_id(&record.id) && seen.insert(record.id.as_str()));
        if !valid {
            return Err(invalid());
        }
        Ok(list.instances)
    }

    fn write_list(&self, instances: Vec<Record>) -> io::Result<()> {
        let raw = serde_json::to_vec_pretty(&List { instances })?;
        write_private(&self.root, &self.root.join(LIST), &raw)
    }

    /// Read, change and write the list while holding its lock.
    fn change<T>(
        &self,
        change: impl FnOnce(&mut Vec<Record>) -> Result<T, ChangeError>,
    ) -> Result<T, ChangeError> {
        ensure_private(&self.root)?;
        let _lock = ListLock::take(&self.root.join(LOCK))?;
        let mut list = self.read_list()?;
        let done = change(&mut list)?;
        self.write_list(list)?;
        Ok(done)
    }

    /// Add a signed-out instance with its directories.
    pub fn add(&self, name: &str, hostname: &str) -> Result<Record, ChangeError> {
        let name = normalize_codex_instance_name(name).map_err(ChangeError::Refused)?;
        let mut added = None;
        let result = self.change(|list| {
            if list.len() >= CODEX_INSTANCES_MAX {
                return Err(ChangeError::Refused(format!(
                    "{hostname} already has {CODEX_INSTANCES_MAX} Codex logins, the most it can keep. Delete one first."
                )));
            }
            check_free(list, &name, None, hostname)?;
            let id = loop {
                let id = Uuid::new_v4().simple().to_string()[..12].to_string();
                if !list.iter().any(|other| other.id == id) && !self.dir(&id).0.exists() {
                    break id;
                }
            };
            let filling = self.root.join(format!("{ADDING}{id}"));
            added = Some(filling.clone());
            InstanceDir(filling.clone()).create()?;
            let dir = self.dir(&id);
            fs::rename(&filling, &dir.0)?;
            added = Some(dir.0);
            let record = Record::new(id, name);
            list.push(record.clone());
            Ok(record)
        });
        // Nothing is left behind of an instance that did not make the list.
        if let (Err(_), Some(added)) = (&result, added) {
            remove_whatever(&added);
        }
        result
    }

    /// The name as it is now stored.
    pub fn rename(&self, id: &str, name: &str, hostname: &str) -> Result<String, ChangeError> {
        let name = normalize_codex_instance_name(name).map_err(ChangeError::Refused)?;
        self.change(|list| {
            check_free(list, &name, Some(id), hostname)?;
            let record = find(list, id)?;
            record.name = name.clone();
            Ok(name)
        })
    }

    pub fn change_record(
        &self,
        id: &str,
        change: impl FnOnce(&mut Record),
    ) -> Result<(), ChangeError> {
        self.change(|list| {
            change(find(list, id)?);
            Ok(())
        })
    }

    /// Remove an instance's directory and take it off the list. The login must
    /// be gone already.
    pub fn delete(&self, id: &str) -> Result<(), ChangeError> {
        let leaving = self.root.join(format!("{DELETING}{id}"));
        match fs::rename(self.dir(id).0, &leaving) {
            Ok(()) => remove_whatever(&leaving),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        self.change(|list| {
            list.retain(|record| record.id != id);
            Ok(())
        })
    }

    /// Finish what an earlier daemon left half-done: unfinished directories go,
    /// and so does an entry whose directory is already gone.
    pub fn clean_up(&self) {
        let Ok(entries) = fs::read_dir(&self.root) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            if [ADDING, DELETING, WRITING]
                .iter()
                .any(|prefix| name.starts_with(prefix))
            {
                remove_whatever(&entry.path());
            }
        }
        let Ok(list) = self.read_list() else { return };
        let gone: Vec<String> = list
            .into_iter()
            .map(|record| record.id)
            .filter(|id| {
                fs::symlink_metadata(self.dir(id).0)
                    .is_err_and(|error| error.kind() == ErrorKind::NotFound)
            })
            .collect();
        if gone.is_empty() {
            return;
        }
        tracing::warn!(ids = ?gone, "Codex instances without a directory are taken off the list");
        let _ = self.change(|list| {
            list.retain(|record| !gone.contains(&record.id));
            Ok(())
        });
    }
}

fn find<'a>(list: &'a mut [Record], id: &str) -> Result<&'a mut Record, ChangeError> {
    list.iter_mut()
        .find(|record| record.id == id)
        .ok_or(ChangeError::Io(ErrorKind::NotFound))
}

/// Names are unique on a machine ignoring case.
fn check_free(
    list: &[Record],
    name: &str,
    except: Option<&str>,
    hostname: &str,
) -> Result<(), ChangeError> {
    let folded = name.to_lowercase();
    let taken = list
        .iter()
        .any(|other| Some(other.id.as_str()) != except && other.name.to_lowercase() == folded);
    if taken {
        return Err(ChangeError::Refused(format!(
            "{hostname} already has a Codex login with that name. Choose another name."
        )));
    }
    Ok(())
}

/// One instance's directory.
#[derive(Clone)]
pub(super) struct InstanceDir(PathBuf);

impl InstanceDir {
    #[cfg(test)]
    pub fn at(path: PathBuf) -> Self {
        Self(path)
    }

    pub fn paths(&self) -> CodexInstancePaths {
        CodexInstancePaths {
            home: self.0.join("home"),
            sqlite: self.0.join("sqlite"),
        }
    }

    pub fn auth_file(&self) -> PathBuf {
        self.paths().home.join("auth.json")
    }

    fn usage_file(&self) -> PathBuf {
        self.0.join("usage.json")
    }

    pub fn create(&self) -> io::Result<()> {
        let paths = self.paths();
        for dir in [&self.0, &paths.home, &paths.sqlite] {
            DirBuilder::new().mode(0o700).create(dir)?;
            check_private(dir)?;
        }
        let mut config = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(paths.home.join("config.toml"))?;
        config.write_all(CONFIG.as_bytes())
    }

    /// Whether every directory is this user's own, private and no link, and the
    /// login is no link either. A link could lead into the owner's `~/.codex`,
    /// and so spend, or on a sign-out end, the Default login.
    pub fn is_private(&self) -> bool {
        let paths = self.paths();
        check_private(&self.0).is_ok()
            && check_private(&paths.home).is_ok()
            && check_private(&paths.sqlite).is_ok()
            && !fs::symlink_metadata(self.auth_file()).is_ok_and(|meta| meta.is_symlink())
    }

    /// Whether a login is stored, by the file's existence only. An error other
    /// than "not found" counts as stored: nothing may be called signed out
    /// that could still hold a login.
    pub fn login_stored(&self) -> bool {
        match fs::symlink_metadata(self.auth_file()) {
            Ok(_) => true,
            Err(error) => error.kind() != ErrorKind::NotFound,
        }
    }

    /// Remove the stored login without reading it.
    pub fn remove_login(&self) -> io::Result<()> {
        match fs::remove_file(self.auth_file()) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(error),
            _ => Ok(()),
        }
    }

    pub fn read_limits(&self) -> Option<UsageLimits> {
        crate::usage::read_cached_codex_instance_limits(&self.usage_file())
    }

    pub fn write_limits(&self, limits: &UsageLimits) -> io::Result<()> {
        write_private(&self.0, &self.usage_file(), &serde_json::to_vec(limits)?)
    }

    pub fn remove_limits(&self) {
        let _ = fs::remove_file(self.usage_file());
    }

    /// Remove what a process of a deleted instance wrote after the deletion.
    pub fn remove_all(&self) {
        remove_whatever(&self.0);
    }
}

/// `path` is a directory of this user, not a link, with mode 0700. One that is
/// more open is refused rather than repaired: whoever opened it may have read
/// or replaced what is inside.
fn check_private(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir() || meta.uid() != unsafe { libc::getuid() } || meta.mode() & 0o777 != 0o700 {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

fn ensure_private(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
        _ => {}
    }
    check_private(path)
}

/// Replace `target` with `contents` in one step, readable by this user only.
fn write_private(dir: &Path, target: &Path, contents: &[u8]) -> io::Result<()> {
    let mut file = tempfile::Builder::new().prefix(WRITING).tempfile_in(dir)?;
    file.write_all(contents)?;
    file.as_file().sync_all()?;
    file.persist(target).map_err(|error| error.error)?;
    Ok(())
}

fn remove_whatever(path: &Path) {
    let removed = match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => fs::remove_dir_all(path),
        Ok(_) => fs::remove_file(path),
        Err(_) => return,
    };
    if let Err(error) = removed {
        tracing::warn!(kind = %error.kind(), "part of a Codex instance's directory could not be removed yet");
    }
}

struct ListLock(File);

impl ListLock {
    fn take(path: &Path) -> io::Result<Self> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(path)?;
        fs2::FileExt::lock_exclusive(&file)?;
        Ok(Self(file))
    }
}

impl Drop for ListLock {
    fn drop(&mut self) {
        // Closing alone need not release it: a process being started may hold
        // a copy of the descriptor until its exec.
        let _ = fs2::FileExt::unlock(&self.0);
    }
}
