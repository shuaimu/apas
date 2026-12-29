//! The process group of a terminal's provider, told apart from a later group
//! with the same number.
//!
//! A group is numbered after its first process. The system gives that number
//! out again once the process was reaped and the group is empty, possibly to
//! another tab's agent, and `kill(2)` takes a number and nothing else. So a
//! group is only signalled while something proves that it is still the one the
//! terminal started: for the provider's own parent, that it has not reaped the
//! provider yet, and for everyone else a process seen in the group before that
//! is still in it. As long as one is, the number belongs to nobody else.

/// One process. A later one with the same pid started at another time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Process {
    pid: i32,
    /// In whatever unit the system counts.
    started: u64,
}

impl Process {
    pub(crate) fn of(pid: i32) -> Option<Self> {
        let started = facts(pid)?.started;
        Some(Self { pid, started })
    }

    fn facts(self) -> Option<Facts> {
        facts(self.pid).filter(|facts| facts.started == self.started)
    }

    pub(crate) fn running(self) -> bool {
        self.facts().is_some_and(|facts| !facts.exited)
    }

    pub(crate) fn signal(self, signal: libc::c_int) {
        if self.pid > 1 && self.running() {
            // SAFETY: kill takes no pointers. The process was just seen.
            unsafe { libc::kill(self.pid, signal) };
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ProviderGroup {
    number: i32,
    /// Processes that were in it while it was known to be the provider's.
    /// Without one, nothing proves the number, and nothing is signalled.
    known: Vec<Process>,
}

impl ProviderGroup {
    /// The group a running provider leads. `parent` is the process that
    /// started it: another process with this number has another parent.
    pub(crate) fn led_by_child_of(parent: i32, number: i32) -> Self {
        let known = facts(number)
            .filter(|facts| facts.parent == parent && facts.group == number)
            .map(|facts| Process {
                pid: number,
                started: facts.started,
            });
        Self {
            number,
            known: known.into_iter().collect(),
        }
    }

    /// The group of a child of this process that it has not reaped, with
    /// everything the child leaves behind in it. Call it before the reaping.
    pub(crate) fn of_unreaped_child(number: i32) -> Self {
        Self {
            number,
            known: members(number),
        }
    }

    /// A number that may be anyone's by now.
    pub(crate) fn unproven(number: i32) -> Self {
        Self {
            number,
            known: Vec::new(),
        }
    }

    pub(crate) fn number(&self) -> i32 {
        self.number
    }

    /// Whether the number is still this group's. Also looks who is in it now,
    /// so that the group stays known when the processes seen before exit.
    pub(crate) fn is_ours(&mut self) -> bool {
        let now = members(self.number);
        // Asked after the list was made: a process that was in the group
        // before and still is has held the number all along.
        let ours = self
            .known
            .iter()
            .any(|process| process.facts().is_some_and(|it| it.group == self.number));
        if ours && !now.is_empty() {
            self.known = now;
        }
        ours
    }

    /// Whether anything of it still runs, as of the last [`Self::is_ours`].
    pub(crate) fn running(&self) -> bool {
        self.known.iter().any(|process| process.running())
    }

    /// Whether the number is in use, by whomever.
    pub(crate) fn number_in_use(&self) -> bool {
        // SAFETY: signal 0 only asks whether the group has a member.
        self.number > 1 && unsafe { libc::kill(-self.number, 0) } == 0
    }

    /// Signal the group, if it is still this one.
    pub(crate) fn signal(&mut self, signal: libc::c_int) -> bool {
        let ours = self.number > 1 && self.is_ours();
        if ours {
            // SAFETY: kill takes no pointers.
            unsafe { libc::kill(-self.number, signal) };
        }
        ours
    }
}

/// Wait until a child has exited, without reaping it: its number stays its own.
/// `false` when it cannot be waited for, as when it was reaped already.
pub(crate) fn wait_without_reaping(child: i32) -> bool {
    loop {
        if unreaped_child(child, libc::WEXITED | libc::WNOWAIT) {
            return true;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return false;
        }
    }
}

/// Whether `pid` is a child of this process that has not been reaped, so that
/// its number is its own whether it still runs or not.
pub(crate) fn is_unreaped_child(pid: i32) -> bool {
    unreaped_child(pid, libc::WEXITED | libc::WNOWAIT | libc::WNOHANG)
}

fn unreaped_child(pid: i32, options: libc::c_int) -> bool {
    let Ok(id) = libc::id_t::try_from(pid) else {
        return false;
    };
    // SAFETY: siginfo_t is plain data, and waitid writes only into it.
    unsafe {
        let mut info: libc::siginfo_t = std::mem::zeroed();
        libc::waitid(libc::P_PID, id, &mut info, options) == 0
    }
}

/// Kill a provider and reap it. Nothing if it was reaped before: portable-pty's
/// `kill` sends its first signal to the bare number even then.
pub(crate) fn end_child(child: &mut (dyn portable_pty::Child + Send + Sync)) {
    if matches!(child.try_wait(), Ok(None)) {
        let _ = child.kill();
        let _ = child.wait();
    }
}

struct Facts {
    parent: i32,
    group: i32,
    started: u64,
    /// It only waits to be reaped.
    exited: bool,
}

#[cfg(target_os = "linux")]
fn facts(pid: i32) -> Option<Facts> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // proc_pid_stat(5). The command name, field 2, may hold spaces and
    // parentheses, so count from its end, where field 3 follows.
    let (_, rest) = stat.rsplit_once(") ")?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    Some(Facts {
        exited: matches!(*fields.first()?, "Z" | "X" | "x"),
        parent: fields.get(1)?.parse().ok()?,
        group: fields.get(2)?.parse().ok()?,
        started: fields.get(19)?.parse().ok()?,
    })
}

/// macOS answers nothing for a process that waits to be reaped, so there an
/// exited provider proves nothing any more, and what it left behind does.
#[cfg(target_os = "macos")]
fn facts(pid: i32) -> Option<Facts> {
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: proc_bsdinfo is plain data of the size given.
    let info = unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let read = libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            std::ptr::addr_of_mut!(info).cast(),
            size,
        );
        (read == size).then_some(info)?
    };
    Some(Facts {
        parent: i32::try_from(info.pbi_ppid).ok()?,
        group: i32::try_from(info.pbi_pgid).ok()?,
        started: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
        exited: false,
    })
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn facts(_pid: i32) -> Option<Facts> {
    None
}

/// Every process in a group now, whoever's it is.
fn members(number: i32) -> Vec<Process> {
    pids_near(number)
        .into_iter()
        .filter_map(|pid| {
            let facts = facts(pid).filter(|facts| facts.group == number)?;
            Some(Process {
                pid,
                started: facts.started,
            })
        })
        .collect()
}

/// Pids to look for the group's members in: all of them here.
#[cfg(target_os = "linux")]
fn pids_near(_number: i32) -> Vec<i32> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse().ok())
        .collect()
}

#[cfg(target_os = "macos")]
fn pids_near(number: i32) -> Vec<i32> {
    let mut pids: Vec<i32> = vec![0; 4096];
    // SAFETY: the size given is the buffer's own.
    unsafe {
        libc::proc_listpgrppids(
            number,
            pids.as_mut_ptr().cast(),
            std::mem::size_of_val(pids.as_slice()) as libc::c_int,
        );
    }
    pids.retain(|pid| *pid > 0);
    pids
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn pids_near(_number: i32) -> Vec<i32> {
    Vec::new()
}

#[cfg(all(test, target_os = "linux"))]
#[path = "provider_group/tests.rs"]
pub(crate) mod tests;
