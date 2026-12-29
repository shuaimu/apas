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
//!   <id>                      0600   an empty file, where a deleted one was
//! ```
//!
//! `auth.json` is never opened here. Whether it exists is all this needs to
//! know, and removing it needs no look inside either.

use std::collections::HashSet;
use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::os::unix::fs::{
    DirBuilderExt as _, MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _,
};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use shared::{
    is_codex_instance_id, normalize_codex_instance_name, CodexAccountLabel, UsageLimits,
    CODEX_INSTANCES_MAX,
};
use uuid::Uuid;

use super::CodexInstancePaths;

pub(super) const ROOT: &str = "codex";
const LIST: &str = "instances.json";
const LOCK: &str = "instances.lock";
/// How long a change waits for the lock.
const LOCK_WAIT: Duration = Duration::from_secs(10);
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

/// What takes an instance's login away.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Closing {
    SignOut,
    Delete,
}

/// A sign-out or a deletion that was accepted and is not finished. It is in
/// the list so that the next daemon finishes what this one does not.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Accepted {
    pub what: Closing,
    /// Who hears of it when it fails. The server asks for some by itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_by: Option<Uuid>,
}

/// Which file the login is in, to notice when it is another one. It is known
/// without a look inside, and says nothing about the login.
///
/// The device is left out: its number can change when the machine restarts.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct LoginFile {
    inode: u64,
    size: u64,
    /// Seconds and nanoseconds. A program can set the first of the two times
    /// back, but not the second.
    modified: (i64, i64),
    changed: (i64, i64),
}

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
    /// The file for which Codex said whose login it is. While another one is
    /// there, or this is absent, that question is open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_file: Option<LoginFile>,
    /// The last login was signed out through APAS, and nobody signed in
    /// through APAS since. A login that appears now was written back by
    /// something that still runs: it is not used, and it is removed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub signed_out: bool,
    /// Marks of the accounts that were signed out here, to notice one that is
    /// written back over a later login.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub signed_out_accounts: Vec<String>,
    /// While this is here no tab starts on the instance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closing: Option<Accepted>,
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
            login_file: None,
            signed_out: false,
            signed_out_accounts: Vec::new(),
            closing: None,
        }
    }

    /// Nothing about the login that is gone.
    pub fn forget_login(&mut self) {
        self.signed_in_by = None;
        self.signed_in_at = None;
        self.account = None;
        self.sign_in = None;
        self.login_file = None;
    }

    /// Whether anything is known about a login.
    pub fn knows_login(&self) -> bool {
        self.signed_in_by.is_some()
            || self.signed_in_at.is_some()
            || self.account.is_some()
            || self.sign_in.is_some()
            || self.login_file.is_some()
    }

    /// The login was signed out through APAS, which is final.
    pub fn sign_out(&mut self) {
        let mark = self.account.as_ref().and_then(|known| self.mark(known));
        if let Some(mark) = mark.filter(|mark| !self.signed_out_accounts.contains(mark)) {
            self.signed_out_accounts.push(mark);
        }
        self.forget_login();
        self.signed_out = true;
    }

    /// Codex said whose login is in `file`.
    pub fn learn(&mut self, account: Option<CodexAccountLabel>, file: Option<LoginFile>) {
        if let Some(mark) = account.as_ref().and_then(|account| self.mark(account)) {
            self.signed_out_accounts.retain(|other| *other != mark);
        }
        self.account = account;
        self.login_file = file;
    }

    pub fn was_signed_out(&self, account: &CodexAccountLabel) -> bool {
        self.mark(account)
            .is_some_and(|mark| self.signed_out_accounts.contains(&mark))
    }

    /// Tells an account from another on this instance without its email, which
    /// is not kept after a sign-out.
    fn mark(&self, account: &CodexAccountLabel) -> Option<String> {
        let email = account.email.as_ref()?.to_lowercase();
        let digest = Sha256::digest(format!("{} {email}", self.id));
        Some(digest[..16].iter().map(|b| format!("{b:02x}")).collect())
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

/// The directory for this user that an administrator prepares.
pub(super) enum Durable {
    InOrder(PathBuf),
    /// Not there, or not private any more.
    NotInOrder(PathBuf),
    /// Not for this process.
    #[cfg_attr(test, allow(dead_code))]
    NotUsed,
}

/// The root directory, canonical. It is created with the first instance.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(super) struct Storage {
    root: PathBuf,
    /// Another root of this machine that also has instances. They are not
    /// used, and somebody has to look at them.
    pub left_out: Option<PathBuf>,
}

impl Storage {
    /// This user's root on this machine.
    #[cfg(not(test))]
    pub fn for_this_machine() -> Result<Self, Unavailable> {
        // A run with a configuration directory of its own must not touch this
        // user's real state, and least of all sign its logins out because
        // another server does not know the people who signed in.
        let durable = if std::env::var_os("APAS_CONFIG_DIR").is_some() {
            Durable::NotUsed
        } else {
            match crate::host_storage::durable_user_root() {
                Some(dir) => Durable::InOrder(dir),
                None => Durable::NotInOrder(crate::host_storage::durable_user_path()),
            }
        };
        Self::select(
            durable,
            crate::config::Config::config_dir().ok(),
            crate::host_storage::on_local_disk,
        )
    }

    /// `durable` when the machine is provisioned, otherwise `config_dir` when
    /// it is on a local disk. Never a shared home: two machines would refresh
    /// one login's tokens. Never `/var/tmp`, which the system cleans.
    ///
    /// A root that has a list stays the machine's root. Otherwise a machine
    /// that is provisioned later, or whose directory is not in order for a
    /// while, would start an empty list elsewhere, and the logins in the first
    /// one would be out of everybody's sight and beyond a sign-out.
    pub fn select(
        durable: Durable,
        config_dir: Option<PathBuf>,
        on_local_disk: impl Fn(&Path) -> io::Result<bool>,
    ) -> Result<Self, Unavailable> {
        // Canonical, because Codex reports canonical paths and the
        // conversation lookup compares them.
        let root = |dir: PathBuf| Some(dir.canonicalize().ok()?.join(ROOT));
        let mut not_in_order = None;
        let durable = match durable {
            Durable::InOrder(dir) => root(dir),
            Durable::NotInOrder(dir) => {
                not_in_order =
                    root(dir).filter(|root| fs::symlink_metadata(root.join(LIST)).is_ok());
                not_in_order.clone()
            }
            Durable::NotUsed => None,
        };
        let config_dir = config_dir
            .filter(|dir| on_local_disk(dir).unwrap_or(false))
            .and_then(root);
        let roots: Vec<PathBuf> = [durable, config_dir].into_iter().flatten().collect();
        let mut listed: Vec<&PathBuf> = roots.iter().filter(|root| has_list(root)).collect();
        if listed.iter().any(|root| has_instances(root)) {
            listed.retain(|root| has_instances(root));
        }
        let mut choice = listed.into_iter();
        let chosen = choice
            .next()
            .or(roots.first())
            .ok_or(Unavailable::NoPrivateStorage)?;
        if not_in_order.as_ref() == Some(chosen) {
            return Err(Unavailable::NotPrivate);
        }
        let storage = Self {
            root: chosen.clone(),
            left_out: choice.next().filter(|root| has_instances(root)).cloned(),
        };
        match check_private(&storage.root) {
            Ok(()) => Ok(storage),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(storage),
            Err(_) => Err(Unavailable::NotPrivate),
        }
    }

    #[cfg(test)]
    pub fn at(root: PathBuf) -> Self {
        Self {
            root,
            left_out: None,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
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
        read_list(&self.root)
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

    /// Bring an instance's entry in line with `record`.
    pub fn save(&self, record: Record) -> Result<(), ChangeError> {
        self.change(|list| {
            let entry = find(list, &record.id)?;
            *entry = record;
            Ok(())
        })
    }

    /// Remove an instance's directory. Its entry stays until
    /// [`Storage::take_off`]. The login must be gone already, except from a
    /// directory that leads elsewhere.
    pub fn remove(&self, id: &str) -> io::Result<()> {
        let leaving = self.root.join(format!("{DELETING}{id}"));
        // From an attempt that failed.
        remove_whatever(&leaving);
        match fs::rename(self.dir(id).0, &leaving) {
            Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
            _ => {}
        }
        // [`Storage::take_off`] insists on it.
        self.dir(id).block();
        remove_whatever(&leaving);
        // Anything else that remains is removed at the next daemon start.
        if InstanceDir(leaving).login_stored() {
            return Err(ErrorKind::Other.into());
        }
        Ok(())
    }

    /// Forget a deleted instance. After this nobody looks at its place any
    /// more, so nothing may be able to write there.
    pub fn take_off(&self, id: &str) -> Result<(), ChangeError> {
        if !self.dir(id).block() {
            return Err(ChangeError::Io(ErrorKind::Other));
        }
        self.change(|list| {
            list.retain(|record| record.id != id);
            Ok(())
        })
    }

    /// Finish what an earlier daemon left half-done: unfinished directories go,
    /// and so does an entry whose directory is already gone. One that is still
    /// being deleted stays, because something can still run on it.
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
            .filter(|record| record.closing.is_none())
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

/// An error reading it counts as a list that is there.
fn has_list(root: &Path) -> bool {
    match fs::symlink_metadata(root.join(LIST)) {
        Ok(_) => true,
        Err(error) => error.kind() != ErrorKind::NotFound,
    }
}

/// So does one that cannot be read as a list with instances.
fn has_instances(root: &Path) -> bool {
    read_list(root).map_or(true, |list| !list.is_empty())
}

fn read_list(root: &Path) -> io::Result<Vec<Record>> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(root.join(LIST));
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

/// How an instance's directories are.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Access {
    /// As APAS made them.
    Private,
    /// This user's own, and open to others.
    Open,
    /// One is a link, or somebody else's. Behind it can be the owner's
    /// `~/.codex`, so that to use it would spend the Default login, and to
    /// sign it out would end that.
    Elsewhere,
    Missing,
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

    pub fn access(&self) -> Access {
        let paths = self.paths();
        let each = [&self.0, &paths.home, &paths.sqlite].map(|dir| access(dir));
        // The worst of them.
        [Access::Elsewhere, Access::Missing, Access::Open]
            .into_iter()
            .find(|access| each.contains(access))
            .unwrap_or(Access::Private)
    }

    /// Whether the login is a link, which can lead to the Default login.
    pub fn login_is_a_link(&self) -> bool {
        fs::symlink_metadata(self.auth_file()).is_ok_and(|meta| meta.is_symlink())
    }

    /// Make the directories private again. Whether others could write there:
    /// what is in them then need not be what this user's Codex left.
    pub fn close_to_others(&self) -> io::Result<bool> {
        let paths = self.paths();
        let mut others_could_write = false;
        // From the outside in, so that nobody else swaps one meanwhile.
        for dir in [&self.0, &paths.home, &paths.sqlite] {
            let meta = fs::symlink_metadata(dir)?;
            if !is_own_directory(&meta) {
                return Err(ErrorKind::PermissionDenied.into());
            }
            others_could_write |= meta.mode() & 0o022 != 0;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        }
        Ok(others_could_write)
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

    /// `None` when there is none, or nothing can be said.
    pub fn login_file(&self) -> Option<LoginFile> {
        let meta = fs::symlink_metadata(self.auth_file()).ok()?;
        Some(LoginFile {
            inode: meta.ino(),
            size: meta.size(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }

    /// Remove the stored login without reading it. If it is a link, only the
    /// link goes.
    pub fn remove_login(&self) -> io::Result<()> {
        if self.access() == Access::Elsewhere {
            return Err(ErrorKind::PermissionDenied.into());
        }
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

    /// Leave an empty file in the place of a deleted instance, and remove what
    /// is there. A Codex that still runs on it would create the directory again
    /// to store its login; in a file it cannot. The file stays for good, as
    /// nobody knows when the last such Codex ends. Whether it is there.
    pub fn block(&self) -> bool {
        // More than once, for a Codex that writes at this very moment.
        for _ in 0..3 {
            let mut file = OpenOptions::new();
            match file.write(true).create_new(true).mode(0o600).open(&self.0) {
                Ok(_) => return true,
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(_) => return false,
            }
            if fs::symlink_metadata(&self.0).is_ok_and(|meta| meta.is_file()) {
                return true;
            }
            remove_whatever(&self.0);
        }
        false
    }
}

fn is_own_directory(meta: &fs::Metadata) -> bool {
    meta.is_dir() && meta.uid() == unsafe { libc::getuid() }
}

fn access(dir: &Path) -> Access {
    match fs::symlink_metadata(dir) {
        Ok(meta) if !is_own_directory(&meta) => Access::Elsewhere,
        Ok(meta) if meta.mode() & 0o777 != 0o700 => Access::Open,
        Ok(_) => Access::Private,
        Err(error) if error.kind() == ErrorKind::NotFound => Access::Missing,
        // It is inside one that lets not even this user in.
        Err(error) if error.kind() == ErrorKind::PermissionDenied => Access::Open,
        Err(_) => Access::Elsewhere,
    }
}

/// `path` is a directory of this user, not a link, with mode 0700. One that is
/// more open is not used: whoever opened it may have read or replaced what is
/// inside.
fn check_private(path: &Path) -> io::Result<()> {
    match access(path) {
        Access::Private => Ok(()),
        Access::Missing => Err(ErrorKind::NotFound.into()),
        Access::Open | Access::Elsewhere => Err(ErrorKind::PermissionDenied.into()),
    }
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
        // Only the daemon takes it, for a moment. A sign-out must not wait for
        // ever for something that holds it and hangs.
        let deadline = Instant::now() + LOCK_WAIT;
        while let Err(error) = fs2::FileExt::try_lock_exclusive(&file) {
            if error.kind() != fs2::lock_contended_error().kind() {
                return Err(error);
            }
            if Instant::now() >= deadline {
                return Err(ErrorKind::TimedOut.into());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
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
