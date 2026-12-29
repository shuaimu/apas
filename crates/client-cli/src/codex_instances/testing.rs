//! For tests, in this module and in others.
//!
//! [`TestInstance`] is an instance that the functions of `codex_instances`
//! know, so that code which launches tabs can be tested against them.
//!
//! [`StandIn`] is a machine of its own, with a stand-in for Codex.

use std::fs;
use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tempfile::TempDir;
use tracing_subscriber::layer::SubscriberExt as _;
use uuid::Uuid;

use super::service::{Service, Settings, Timings};
use super::storage::{Durable, InstanceDir, Record, Storage, Unavailable};
use super::CodexInstancePaths;

/// The service that tests see in place of this user's own: an empty list, no
/// Codex to run, and only the instances that tests put in it.
pub(super) fn empty_service() -> Service {
    let service = service_on(Ok(Storage::at("/no/such/directory".into())));
    // Otherwise each question would load the (empty) list again.
    service.in_charge_for_test();
    service
}

/// A machine that has only this.
pub(super) fn service_on(storage: Result<Storage, Unavailable>) -> Service {
    Service::new(Settings {
        hostname: "test-host".into(),
        storage: Box::new(move || storage.clone()),
        program: Arc::new(|| None),
        end_hosts: Arc::new(|_| 0),
        usage_url: "http://127.0.0.1:9/".into(),
        timings: Timings::default(),
    })
}

/// A Codex instance of this machine in a temporary directory, with a random
/// id. It is gone when this is dropped. Tests that run at the same time do not
/// see each other's, except that `subscribe` delivers every test's events:
/// compare the instance id.
///
/// ```ignore
/// let instance = TestInstance::signed_in();
/// let (paths, lease) = codex_instances::begin_launch(&instance.id, project, 7).unwrap();
/// assert_eq!(paths, instance.paths);
/// instance.sign_out(); // the event is sent, and launches are refused
/// drop(lease); // the tab's process ended
/// assert_eq!(instance.running_tabs(), 0);
/// ```
pub(crate) struct TestInstance {
    pub id: String,
    pub paths: CodexInstancePaths,
    _directory: TempDir,
}

impl TestInstance {
    pub fn signed_in() -> Self {
        let instance = Self::signed_out();
        instance.sign_in();
        instance
    }

    pub fn signed_out() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let id = Uuid::new_v4().simple().to_string()[..12].to_string();
        let dir = InstanceDir::at(directory.path().canonicalize().unwrap().join(&id));
        dir.create().unwrap();
        let paths = dir.paths();
        super::service().insert_for_test(Record::new(id.clone(), format!("Test {id}")), dir);
        Self {
            id,
            paths,
            _directory: directory,
        }
    }

    /// Store a login. It is no real one. Leases from now on have another
    /// `sign_in` than before.
    pub fn sign_in(&self) {
        std::fs::write(self.paths.home.join("auth.json"), "{}").unwrap();
        super::service().sign_in_for_test(&self.id);
    }

    /// What a tab sees of a sign-out: its launch is refused, and the event
    /// that ends it is sent.
    pub fn sign_out(&self) {
        super::service().close_for_test(&self.id, false);
    }

    /// The same for a deletion.
    pub fn delete(&self) {
        super::service().close_for_test(&self.id, true);
    }

    /// How many tabs are counted in.
    pub fn running_tabs(&self) -> usize {
        super::service().running_tabs(&self.id)
    }
}

impl Drop for TestInstance {
    fn drop(&mut self) {
        super::service().remove_for_test(&self.id);
    }
}

/// What the stand-in shows for a sign-in. No log may contain it.
pub(crate) const USER_CODE: &str = "WXYZ-12345";
/// In the login that the stand-in stores.
pub(crate) const ACCESS_TOKEN: &str = "secret-access-token";
pub(crate) const EMAIL: &str = "person@example.com";

/// A small program that answers like `codex app-server`. Its first word on
/// what to do is the file `mode`, read when it starts:
///
/// - `ok` signs in once the file `approved` exists,
/// - `refuses`, `not-stored`: that sign-in ends without a login,
/// - `late` stores a login while it is being cancelled,
/// - `foreign`, `old`, `older`, `silent`, `dies`: no code is given,
/// - `silent` does not answer a log-out either,
/// - `silent-logout`, `silent-account`: only that is not answered,
/// - `stubborn` does not end when its input is closed,
/// - `keeps-login` answers a log-out and leaves the file,
/// - `no-account`, `old-account`, `sees-nothing` do not say whose login it is,
/// - `other-provider` sees no login and needs none,
/// - `hesitates` sees no login, and says so once the file `go` exists,
/// - `only-mine` says it only of a login that it stored itself,
/// - `api-key` has another kind of login,
/// - `refreshes` stores the login again whenever it is asked that,
/// - `overwritten`: right after it stored the login, that of [`EMAIL`] is
///   stored over it, as by a Codex that still ran with an earlier one.
///
/// The login belongs to the person in the file `email`, or to [`EMAIL`]. Like
/// the real one, a process that stored a login answers from its memory, and
/// another one from what the file says, if it says it.
/// It always starts a second process that would outlive it.
const CODEX: &str = r#"#!/bin/sh
ctl='@CTL@'
mode=$(cat "$ctl/mode")
echo $$ >> "$ctl/pids"
sleep 600 &
echo $! >> "$ctl/pids"
echo "args $*" >> "$ctl/calls"
printf '%s\n' "$CODEX_HOME" "$CODEX_SQLITE_HOME" "[$CODEX_ACCESS_TOKEN]" "[$CODEX_API_KEY]" > "$ctl/env"
if [ "$*" = "app-server daemon stop" ]; then
    rm -f "$CODEX_HOME/app-server-control/app-server-control.sock"
    exit 0
fi

answer() { printf '{"id":%s,"result":%s}\n' "$id" "$1"; }
refuse() { printf '{"id":%s,"error":{"code":%s,"message":"%s"}}\n' "$id" "$1" "$2"; }
completed() { printf '{"method":"account/login/completed","params":{"loginId":"login-1","success":%s,"error":%s}}\n' "$1" "$2"; }
person() { cat "$ctl/email" 2> /dev/null || echo person@example.com; }
login_of() { echo '{"email":"'"$1"'","tokens":{"access_token":"secret-access-token","refresh_token":"secret-refresh-token","account_id":"account-1"}}' > "$CODEX_HOME/auth.json"; }
store() { person > "$ctl/mine.$$"; login_of "$(person)"; }
approval() {
    while [ ! -e "$ctl/approved" ]; do sleep 0.02; done
    case $mode in
        refuses) completed false '"code WXYZ-12345 \u001b[31mturned down\r\nby policy"' ;;
        not-stored) completed true null ;;
        overwritten) store; login_of person@example.com; completed true null ;;
        *) store; completed true null ;;
    esac
}

echo 'a line that is not a message'
waiting=
while IFS= read -r line; do
    id=${line#*'"id":'}
    id=${id%%[!0-9]*}
    method=${line#*'"method":"'}
    method=${method%%'"'*}
    echo "$method" >> "$ctl/calls"
    case $mode:$method in
        *:initialize) answer '{"userAgent":"stand-in"}' ;;
        old:account/login/start) refuse -32601 'Method not found' ;;
        older:account/login/start) refuse -32600 'Invalid request: unknown variant `account/login/start`' ;;
        silent:account/login/start) ;;
        dies:account/login/start) exit 1 ;;
        foreign:account/login/start)
            answer '{"type":"chatgptDeviceCode","loginId":"login-1","verificationUrl":"https://auth.openai.com.example.org/codex/device","userCode":"WXYZ-12345"}' ;;
        *:account/login/start)
            answer '{"type":"chatgptDeviceCode","loginId":"login-1","verificationUrl":"https://auth.openai.com/codex/device","userCode":"WXYZ-12345"}'
            approval &
            waiting=$!
            echo $waiting >> "$ctl/pids" ;;
        *:account/login/cancel)
            kill $waiting
            [ $mode = late ] && store
            answer '{"status":"canceled"}'
            completed false '"Login was not completed"' ;;
        silent-account:account/read) ;;
        no-account:account/read) refuse -32600 'the login could not be read' ;;
        old-account:account/read) refuse -32601 'Method not found' ;;
        sees-nothing:account/read) answer '{"account":null,"requiresOpenaiAuth":true}' ;;
        other-provider:account/read) answer '{"account":null,"requiresOpenaiAuth":false}' ;;
        hesitates:account/read)
            while [ ! -e "$ctl/go" ]; do sleep 0.02; done
            answer '{"account":null,"requiresOpenaiAuth":true}' ;;
        api-key:account/read) answer '{"account":{"type":"apiKey"},"requiresOpenaiAuth":true}' ;;
        *:account/read)
            [ $mode = refreshes ] && store
            if [ $mode = only-mine ] && [ ! -e "$ctl/mine.$$" ]; then
                refuse -32600 'the login could not be read'
            elif [ -e "$CODEX_HOME/auth.json" ]; then
                email=$(cat "$ctl/mine.$$" 2> /dev/null || sed -n 's/.*"email":"\([^"]*\)".*/\1/p' "$CODEX_HOME/auth.json")
                [ "$email" ] || email=$(person)
                answer '{"account":{"type":"chatgpt","email":"'"$email"'","planType":"pro"},"requiresOpenaiAuth":true}'
            else
                answer '{"account":null,"requiresOpenaiAuth":true}'
            fi ;;
        silent:account/logout | silent-logout:account/logout) ;;
        keeps-login:account/logout) answer '{}' ;;
        *:account/logout) rm -f "$CODEX_HOME/auth.json"; answer '{}' ;;
    esac
done
[ $mode = stubborn ] && sleep 600
exit 0
"#;

/// Limits that a test need not wait for, and that a loaded machine keeps.
pub(super) fn timings() -> Timings {
    Timings {
        answer: Duration::from_secs(60),
        code_lifetime: Duration::from_secs(900),
        close: Duration::from_secs(5),
        tabs: Duration::from_secs(60),
        quiet: Duration::from_secs(60),
        settle: Duration::from_millis(500),
        remind: Duration::from_millis(50),
        check: Duration::from_millis(50),
        retry: Duration::from_secs(900),
        ask_again: Duration::from_millis(50),
        ask_rarely: Duration::from_millis(400),
    }
}

/// A machine with private storage and a stand-in for Codex, both in a
/// temporary directory.
pub(crate) struct StandIn {
    directory: TempDir,
    /// Pane hosts that no project has, for the next one who ends them.
    pub hosts: Arc<AtomicUsize>,
}

impl StandIn {
    pub fn new(mode: &str) -> Self {
        let stand_in = Self {
            directory: tempfile::tempdir().unwrap(),
            hosts: Arc::default(),
        };
        fs::DirBuilder::new()
            .mode(0o700)
            .create(stand_in.durable())
            .unwrap();
        let control = stand_in.directory.path().display().to_string();
        let program = stand_in.path("codex");
        fs::write(&program, CODEX.replace("@CTL@", &control)).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        stand_in.set_mode(mode);
        stand_in
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    fn durable(&self) -> PathBuf {
        self.path("durable")
    }

    /// Where the list and the instances are.
    pub fn root(&self) -> PathBuf {
        self.durable().canonicalize().unwrap().join("codex")
    }

    pub fn set_mode(&self, mode: &str) {
        fs::write(self.path("mode"), mode).unwrap();
    }

    /// The person enters the code at OpenAI.
    pub fn approve(&self) {
        fs::write(self.path("approved"), "").unwrap();
    }

    /// What was asked of Codex so far, in order.
    pub fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.path("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The service of this machine, in charge of it. Call it again for the
    /// daemon's next start.
    pub(super) fn service_with(&self, timings: Timings, usage_url: &str) -> Service {
        let service = self.bystander_with(timings, usage_url);
        service.take_charge();
        service
    }

    /// What a project that runs without the daemon has.
    pub fn bystander(&self) -> Service {
        self.bystander_with(timings(), "http://127.0.0.1:9/")
    }

    fn bystander_with(&self, timings: Timings, usage_url: &str) -> Service {
        let durable = self.durable();
        let program = self.path("codex");
        let hosts = self.hosts.clone();
        Service::new(Settings {
            hostname: "zoo-005".into(),
            storage: Box::new(move || {
                Storage::select(Durable::InOrder(durable.clone()), None, |_| Ok(true))
            }),
            program: Arc::new(move || program.exists().then(|| program.clone())),
            end_hosts: Arc::new(move |_| hosts.swap(0, Ordering::SeqCst)),
            usage_url: usage_url.into(),
            timings,
        })
    }

    pub fn service(&self) -> Service {
        // Nothing listens there.
        self.service_with(timings(), "http://127.0.0.1:9/")
    }

    /// Every process that the stand-in was started as, or started, has ended.
    pub async fn assert_nothing_runs(&self) {
        let pids = fs::read_to_string(self.path("pids")).unwrap_or_default();
        let deadline = Instant::now() + Duration::from_secs(20);
        for pid in pids.lines().map(|pid| pid.parse::<i32>().unwrap()) {
            while runs(pid) {
                assert!(Instant::now() < deadline, "process {pid} is left behind");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
}

fn runs(pid: i32) -> bool {
    // SAFETY: signal 0 only asks.
    if unsafe { libc::kill(pid, 0) } != 0 {
        return false;
    }
    // One that ended and waits for a slow init counts as ended.
    fs::read_to_string(format!("/proc/{pid}/stat")).map_or(true, |stat| {
        !stat.rsplit(')').next().unwrap_or("").starts_with(" Z")
    })
}

/// Everything that this thread logs from now on, down to trace: what is said
/// nowhere is safe at any level.
pub(crate) struct CapturedLog {
    written: Arc<Mutex<Vec<u8>>>,
    _logging: tracing::subscriber::DefaultGuard,
}

struct Sink(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl CapturedLog {
    pub fn start() -> Self {
        let written = Arc::<Mutex<Vec<u8>>>::default();
        let sink = written.clone();
        let layer = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(move || Sink(sink.clone()));
        Self {
            written,
            _logging: tracing::subscriber::set_default(tracing_subscriber::registry().with(layer)),
        }
    }

    pub fn text(&self) -> String {
        String::from_utf8(self.written.lock().unwrap().clone()).unwrap()
    }
}
