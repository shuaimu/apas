//! Host-local executable storage. The admin-provisioned user directory under
//! `/var/lib` is durable; existing `/var/tmp` stores remain the safe fallback
//! until a host is provisioned. Never select an NFS-mounted home directory.

use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

const USERS_DIR: &str = "/var/lib/apas/users";
static WARNED_LEGACY_STORAGE: AtomicBool = AtomicBool::new(false);

fn warn_legacy_storage() {
    if !WARNED_LEGACY_STORAGE.swap(true, Ordering::Relaxed) {
        if cfg!(target_os = "macos") {
            // A Mac is not provisioned like the Linux hosts, and needs no
            // `/var/lib` store: `/var/tmp` is local and not cleaned there.
            tracing::info!("host-local provider copies are kept under /var/tmp");
        } else {
            tracing::warn!(
                "durable host-local binary storage is unavailable; using /var/tmp until /var/lib/apas/users/<uid> is provisioned"
            );
        }
    }
}

fn durable_user_root_in(users: &Path, uid: u32, admin_uid: u32) -> Option<PathBuf> {
    // The parent must not allow another user to swap the user directory while
    // APAS is choosing where to execute provider binaries.
    let parent = fs::symlink_metadata(users).ok()?;
    if !parent.is_dir()
        || parent.file_type().is_symlink()
        || parent.uid() != admin_uid
        || parent.mode() & 0o022 != 0
    {
        return None;
    }
    let user = users.join(uid.to_string());
    let meta = fs::symlink_metadata(&user).ok()?;
    if !meta.is_dir()
        || meta.file_type().is_symlink()
        || meta.uid() != uid
        || meta.mode() & 0o7777 != 0o700
    {
        return None;
    }
    Some(user)
}

/// Where [`durable_user_root`] is, whether or not it is in order.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn durable_user_path() -> PathBuf {
    Path::new(USERS_DIR).join(unsafe { libc::getuid() }.to_string())
}

pub(crate) fn durable_user_root() -> Option<PathBuf> {
    let uid = unsafe { libc::getuid() };
    let base = Path::new("/var/lib/apas");
    let meta = fs::symlink_metadata(base).ok()?;
    if !meta.is_dir()
        || meta.file_type().is_symlink()
        || meta.uid() != 0
        || meta.mode() & 0o022 != 0
    {
        return None;
    }
    durable_user_root_in(Path::new(USERS_DIR), uid, 0)
}

/// Whether `path` is on a disk of this machine rather than on a network share.
/// State that belongs to one machine (SQLite databases, logins) must not be on
/// a home directory that several machines mount.
#[cfg(target_os = "linux")]
pub(crate) fn on_local_disk(path: &Path) -> std::io::Result<bool> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: path lives through the call, and only a successful statfs
    // initializes the structure read below.
    if unsafe { libc::statfs(path.as_ptr(), stat.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(!is_network_filesystem(
        unsafe { stat.assume_init() }.f_type as u32,
    ))
}

/// Only the Linux clusters here mount homes over a network.
#[cfg(not(target_os = "linux"))]
pub(crate) fn on_local_disk(_path: &Path) -> std::io::Result<bool> {
    Ok(true)
}

/// NFS, CIFS, SMB2 and SMB, by their `statfs` numbers.
#[cfg(target_os = "linux")]
fn is_network_filesystem(kind: u32) -> bool {
    matches!(kind, 0x6969 | 0xff534d42 | 0xfe534d42 | 0x517b)
}

pub fn legacy_provider_root() -> PathBuf {
    PathBuf::from(format!("/var/tmp/apas-providers-{}", unsafe {
        libc::getuid()
    }))
}

pub fn provider_root() -> PathBuf {
    if let Some(dir) = durable_user_root() {
        return dir.join("providers");
    }
    warn_legacy_storage();
    legacy_provider_root()
}

pub fn pane_host_bin_dir() -> PathBuf {
    if let Some(dir) = durable_user_root() {
        return dir.join("pane-host");
    }
    warn_legacy_storage();
    PathBuf::from(format!("/var/tmp/apas-bin-{}", unsafe { libc::getuid() }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[cfg(target_os = "linux")]
    #[test]
    fn a_network_share_is_not_a_local_disk() {
        for network in [0x6969, 0xff534d42, 0xfe534d42, 0x517b] {
            assert!(is_network_filesystem(network), "{network:#x}");
        }
        // ext, XFS, Btrfs, ZFS, tmpfs and overlayfs.
        for local in [
            0xef53, 0x58465342, 0x9123683e, 0x2fc12fc1, 0x01021994, 0x794c7630,
        ] {
            assert!(!is_network_filesystem(local), "{local:#x}");
        }
        assert!(on_local_disk(Path::new("/proc")).unwrap());
        assert!(on_local_disk(Path::new("/no/such/directory")).is_err());
    }

    #[test]
    fn selects_only_an_owner_private_directory_under_admin_control() {
        let root = tempfile::tempdir().unwrap();
        let users = root.path().join("users");
        let uid = unsafe { libc::getuid() };
        fs::create_dir(&users).unwrap();
        assert!(durable_user_root_in(&users, uid, uid).is_none());
        let user = users.join(uid.to_string());
        fs::create_dir(&user).unwrap();
        fs::set_permissions(&user, fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(durable_user_root_in(&users, uid, uid), Some(user.clone()));
        fs::set_permissions(&user, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(durable_user_root_in(&users, uid, uid).is_none());
        fs::remove_dir(&user).unwrap();
        symlink(root.path(), &user).unwrap();
        assert!(durable_user_root_in(&users, uid, uid).is_none());
        fs::set_permissions(&users, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(durable_user_root_in(&users, uid, uid).is_none());
    }
}
