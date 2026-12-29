use super::*;
use std::os::unix::process::CommandExt as _;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// A process that leads its own group, as an agent does, and has nothing to do
/// with the terminal under test. Ended when this is dropped.
pub(crate) struct Bystander {
    process: Process,
    child: Option<Child>,
}

impl Bystander {
    /// Started by this process, as every provider in a test is.
    pub(crate) fn started_here(script: &str) -> Self {
        let child = Command::new("bash")
            .args(["-c", script])
            .stdin(Stdio::null())
            .process_group(0)
            .spawn()
            .unwrap();
        Self {
            process: Process::of(child.id() as i32).unwrap(),
            child: Some(child),
        }
    }

    pub(crate) fn started_by_another() -> Self {
        let out = Command::new("sh")
            .args(["-c", "setsid sleep 60 </dev/null >/dev/null 2>&1 & echo $!"])
            .output()
            .unwrap();
        let pid = String::from_utf8(out.stdout).unwrap().trim().parse();
        let process = Process::of(pid.unwrap()).unwrap();
        assert!(within(SOON, || facts(process.pid).unwrap().group == process.pid));
        Self {
            process,
            child: None,
        }
    }

    pub(crate) fn pid(&self) -> i32 {
        self.process.pid
    }

    pub(crate) fn runs(&self) -> bool {
        self.process.running()
    }
}

impl Drop for Bystander {
    fn drop(&mut self) {
        self.process.signal(libc::SIGKILL);
        if let Some(child) = &mut self.child {
            let _ = child.wait();
        }
    }
}

impl ProviderGroup {
    /// As if the system had given this group's number to `number`.
    pub(crate) fn renumbered(mut self, number: i32) -> Self {
        self.number = number;
        self
    }
}

const SOON: Duration = Duration::from_secs(20);

fn within(limit: Duration, done: impl Fn() -> bool) -> bool {
    let started = Instant::now();
    while !done() {
        if started.elapsed() > limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

fn this_process() -> i32 {
    std::process::id() as i32
}

/// A provider that leaves a process in its group, and that process.
fn provider_with_a_member(script: &str) -> (Bystander, Process) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("member");
    let provider = Bystander::started_here(&format!(
        "(trap '' HUP; exec sleep 60) & echo $! > {}; {script}",
        file.display()
    ));
    let member = || -> Option<i32> { std::fs::read_to_string(&file).ok()?.trim().parse().ok() };
    assert!(within(SOON, || member().is_some()));
    let member = Process::of(member().unwrap()).unwrap();
    assert_eq!(facts(member.pid).unwrap().group, provider.pid());
    (provider, member)
}

#[test]
fn a_group_is_known_by_its_leader_and_who_started_it() {
    let provider = Bystander::started_here("sleep 60");
    let mut group = ProviderGroup::led_by_child_of(this_process(), provider.pid());
    assert!(group.is_ours() && group.running());

    let other = Bystander::started_by_another();
    for mut stranger in [
        ProviderGroup::led_by_child_of(this_process(), other.pid()),
        ProviderGroup::unproven(provider.pid()),
    ] {
        assert!(!stranger.is_ours() && stranger.number_in_use());
        assert!(!stranger.signal(libc::SIGKILL));
    }
    assert!(!within(Duration::from_millis(300), || {
        !other.runs() || !provider.runs()
    }));

    assert!(group.signal(libc::SIGKILL));
    assert!(within(SOON, || !provider.runs()));
}

/// The pid of a provider that was reaped is given out again, and the new
/// process leads a group too.
#[test]
fn a_later_group_with_the_same_number_is_left_alone() {
    let later = Bystander::started_here("sleep 60");
    let mut group = ProviderGroup::led_by_child_of(this_process(), later.pid());
    group.known[0].started -= 1;

    assert!(!group.signal(libc::SIGKILL));
    assert!(!group.is_ours() && !group.running());
    assert!(!within(Duration::from_millis(300), || !later.runs()));
}

#[test]
fn what_an_exited_provider_left_behind_is_still_its_group() {
    let (mut provider, member) = provider_with_a_member("exit 0");
    let mut child = provider.child.take().unwrap();
    assert!(wait_without_reaping(provider.pid()));
    assert!(is_unreaped_child(provider.pid()));
    let mut group = ProviderGroup::of_unreaped_child(provider.pid());
    child.wait().unwrap();
    assert!(!is_unreaped_child(provider.pid()));
    assert!(!wait_without_reaping(provider.pid()), "does not wait again");

    assert!(group.is_ours() && group.running());
    assert!(group.signal(libc::SIGKILL));
    assert!(within(SOON, || !member.running() && !group.number_in_use()));
    assert!(!group.signal(libc::SIGKILL), "the number is free again");
}

/// Only the leader was seen when the group was noted. It may exit first.
#[test]
fn a_group_stays_known_when_its_leader_exits() {
    let (mut provider, member) = provider_with_a_member("sleep 60");
    let mut group = ProviderGroup::led_by_child_of(this_process(), provider.pid());
    assert!(group.is_ours());

    provider.process.signal(libc::SIGKILL);
    provider.child.take().unwrap().wait().unwrap();

    assert!(group.is_ours() && group.running());
    assert!(group.signal(libc::SIGKILL));
    assert!(within(SOON, || !member.running()));
}

#[test]
fn only_a_child_that_was_not_reaped_vouches_for_its_number() {
    let mut child = Command::new("true").spawn().unwrap();
    let pid = child.id() as i32;
    assert!(wait_without_reaping(pid));
    assert!(is_unreaped_child(pid));
    child.wait().unwrap();
    assert!(!is_unreaped_child(pid));
    assert!(!is_unreaped_child(Bystander::started_by_another().pid()));
}

/// portable-pty sends its first signal to the pid without asking whether the
/// child was reaped.
#[test]
fn a_reaped_child_is_not_killed_again() {
    #[derive(Debug)]
    struct Provider {
        exited: bool,
        killed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }
    impl portable_pty::ChildKiller for Provider {
        fn kill(&mut self) -> std::io::Result<()> {
            self.killed.store(true, std::sync::atomic::Ordering::SeqCst);
            self.exited = true;
            Ok(())
        }
        fn clone_killer(&self) -> Box<dyn portable_pty::ChildKiller + Send + Sync> {
            unreachable!()
        }
    }
    impl portable_pty::Child for Provider {
        fn try_wait(&mut self) -> std::io::Result<Option<portable_pty::ExitStatus>> {
            Ok(self
                .exited
                .then(|| portable_pty::ExitStatus::with_exit_code(0)))
        }
        fn wait(&mut self) -> std::io::Result<portable_pty::ExitStatus> {
            assert!(self.exited, "it would wait for ever");
            Ok(portable_pty::ExitStatus::with_exit_code(0))
        }
        fn process_id(&self) -> Option<u32> {
            None
        }
    }
    for exited in [false, true] {
        let killed = std::sync::Arc::default();
        end_child(&mut Provider {
            exited,
            killed: std::sync::Arc::clone(&killed),
        });
        assert_eq!(killed.load(std::sync::atomic::Ordering::SeqCst), !exited);
    }
}
