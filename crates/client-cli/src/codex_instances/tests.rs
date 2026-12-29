use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt as _};
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use shared::{
    CodexAccountLabel, CodexInstanceAction as Action, CodexInstanceCommand, CodexInstanceReport,
    CodexMachineReport, CodexSignInFailure, CodexSignInState as SignInState, DaemonToServer,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::sync::mpsc;

use super::service::Timings;
use super::storage::{Durable, Storage, Unavailable};
use super::testing::{timings, CapturedLog, StandIn, TestInstance, ACCESS_TOKEN, EMAIL, USER_CODE};
use super::*;

#[test]
fn a_tab_is_counted_in_until_its_lease_is_dropped() {
    let instance = TestInstance::signed_in();
    let project = Uuid::new_v4();
    let mut events = subscribe();

    let (found, lease) = begin_launch(&instance.id, project, 7).unwrap();
    assert_eq!(found, instance.paths);
    assert_eq!(paths(&instance.id), Some(found));
    assert!(is_usable(&instance.id));
    // The same tab's next process while the first one still ends.
    let (_, second) = begin_launch(&instance.id, project, 7).unwrap();
    assert_eq!(instance.running_tabs(), 1);
    assert_eq!(second.sign_in(), lease.sign_in());
    let first_sign_in = lease.sign_in().to_string();
    drop(lease);
    assert_eq!(instance.running_tabs(), 1);
    let (_, other_tab) = begin_launch(&instance.id, project, 8).unwrap();
    assert_eq!(instance.running_tabs(), 2);
    drop((second, other_tab));
    assert_eq!(instance.running_tabs(), 0);

    instance.sign_out();
    let ended = std::iter::from_fn(|| events.try_recv().ok())
        .find(|InstanceEvent::Ended { instance_id, .. }| *instance_id == instance.id);
    assert_eq!(
        ended,
        Some(InstanceEvent::Ended {
            instance_id: instance.id.clone(),
            status: SIGNED_OUT_STATUS,
        })
    );
    assert!(!is_usable(&instance.id));
    assert_eq!(
        begin_launch(&instance.id, project, 7).unwrap_err(),
        SIGNED_OUT_STATUS
    );
    // Its conversations can still be looked up.
    assert!(paths(&instance.id).is_some());

    let (_, lease) = {
        instance.sign_in();
        begin_launch(&instance.id, project, 7).unwrap()
    };
    assert_ne!(lease.sign_in(), first_sign_in);
    drop(lease);
    assert!(is_usable(&instance.id));
    instance.delete();
    assert_eq!(
        begin_launch(&instance.id, project, 7).unwrap_err(),
        MISSING_STATUS
    );
    assert_eq!(paths(&instance.id), None);
}

#[test]
fn an_unknown_or_malformed_id_is_a_missing_instance() {
    for id in ["0123456789ab", "", "../../.codex", "0123456789AB"] {
        assert_eq!(
            begin_launch(id, Uuid::new_v4(), 1).unwrap_err(),
            MISSING_STATUS,
            "{id}"
        );
        assert_eq!(paths(id), None);
        assert!(!is_usable(id));
    }
}

// ---- A machine with a stand-in Codex ----------------------------------------

const NAME: &str = "Team login";

struct Lab {
    codex: StandIn,
    service: Service,
    person: Uuid,
    log: CapturedLog,
}

impl Lab {
    fn new(mode: &str) -> Self {
        Self::with(mode, timings(), "http://127.0.0.1:9/")
    }

    fn with(mode: &str, timings: Timings, usage_url: &str) -> Self {
        let log = CapturedLog::start();
        let codex = StandIn::new(mode);
        Self {
            service: codex.service_with(timings, usage_url),
            codex,
            person: Uuid::new_v4(),
            log,
        }
    }

    async fn ask_as(&self, person: Option<Uuid>, action: Action) -> Result<String, String> {
        ask(&self.service, &Uuid::new_v4().to_string(), person, action).await
    }

    async fn ask(&self, action: Action) -> Result<String, String> {
        self.ask_as(Some(self.person), action).await
    }

    /// Add an instance and say its id.
    async fn add(&self) -> String {
        self.ask(Action::Add { name: NAME.into() }).await.unwrap()
    }

    async fn start_sign_in(&self, id: &str) {
        let action = Action::SignIn {
            instance_id: id.into(),
            notice: 1,
        };
        assert_eq!(self.ask(action).await.as_deref(), Ok(id));
    }

    /// Add an instance and sign in to it.
    async fn add_signed_in(&self) -> String {
        let id = self.add().await;
        self.codex.approve();
        self.start_sign_in(&id).await;
        self.until(&id, |report| report.account.is_some()).await;
        id
    }

    async fn sign_out(&self, id: &str) -> Result<String, String> {
        self.ask(sign_out(id)).await
    }

    async fn cancel(&self, id: &str) -> Result<String, String> {
        self.ask(Action::CancelSignIn {
            instance_id: id.into(),
        })
        .await
    }

    fn report(&self, id: &str) -> CodexInstanceReport {
        let report = self.service.report();
        assert_eq!(report.unavailable_reason, None);
        let mut found = report.instances.into_iter();
        found
            .find(|report| report.instance_id == id)
            .expect("the instance is listed")
    }

    /// The first report of this instance that is as `wanted`.
    async fn until(
        &self,
        id: &str,
        wanted: impl Fn(&CodexInstanceReport) -> bool,
    ) -> CodexInstanceReport {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let report = self.report(id);
            if wanted(&report) {
                return report;
            }
            assert!(
                Instant::now() < deadline,
                "waited too long; now {report:?}, Codex was asked {:?}",
                self.codex.calls()
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// The sign-in is over, one way or another, and so is its Codex.
    async fn until_sign_in_ended(&self, id: &str) -> CodexInstanceReport {
        let report = self.until(id, |report| report.pending.is_none()).await;
        eventually("Codex to end", || {
            (!self.service.has_processes()).then_some(())
        })
        .await;
        report
    }

    fn auth_file(&self, id: &str) -> std::path::PathBuf {
        self.codex.root().join(id).join("home/auth.json")
    }

    /// Nothing runs any more, and the log says nothing it must not.
    async fn finish(self) {
        self.service.stop().await;
        self.codex.assert_nothing_runs().await;
        let log = self.log.text();
        assert!(log.contains("INFO"), "the log was captured");
        for secret in [
            USER_CODE,
            "auth.openai.com",
            "secret-",
            EMAIL,
            NAME,
            "turned down",
        ] {
            assert!(!log.contains(secret), "{secret} is in the log:\n{log}");
        }
        let list = fs::read_to_string(self.codex.root().join("instances.json")).unwrap_or_default();
        for secret in [USER_CODE, "secret-"] {
            assert!(!list.contains(secret), "{secret} is in the list");
        }
    }
}

fn sign_out(id: &str) -> Action {
    Action::SignOut {
        instance_id: id.into(),
    }
}

fn delete(id: &str) -> Action {
    Action::Delete {
        instance_id: id.into(),
    }
}

async fn ask(
    service: &Service,
    request_id: &str,
    requested_by: Option<Uuid>,
    action: Action,
) -> Result<String, String> {
    let (answer_to, mut answers) = mpsc::unbounded_channel();
    let command = CodexInstanceCommand {
        request_id: request_id.into(),
        requested_by,
        action,
    };
    service.submit(command, answer_to);
    let answer = answers.recv().await.expect("one answer");
    let DaemonToServer::CodexInstanceReceipt {
        request_id: answered,
        accepted,
        reason,
        instance_id,
    } = answer
    else {
        panic!("not a receipt");
    };
    assert_eq!(answered, request_id);
    assert!(answers.recv().await.is_none(), "one answer only");
    match (accepted, reason, instance_id) {
        (true, None, Some(id)) => Ok(id),
        (false, Some(reason), None) => Err(reason),
        other => panic!("an odd receipt: {other:?}"),
    }
}

async fn eventually<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(Instant::now() < deadline, "waited too long for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

/// Longer than several of the checks that `timings` makes.
async fn some_checks() {
    tokio::time::sleep(Duration::from_millis(300)).await;
}

/// Answers every usage request with the same limits. The address, and the
/// heads of the requests.
async fn usage_server() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/usage", listener.local_addr().unwrap());
    let heads = Arc::new(Mutex::new(Vec::new()));
    let seen = heads.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await.unwrap());
            }
            seen.lock().unwrap().push(String::from_utf8(head).unwrap());
            let body = r#"{"rate_limit":{"primary_window":{"used_percent":12.5}}}"#;
            let answer = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(answer.as_bytes()).await.unwrap();
        }
    });
    (url, heads)
}

fn mode_of(path: &Path) -> u32 {
    fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
}

// ---- The list ---------------------------------------------------------------

#[tokio::test]
async fn an_instance_is_added_in_private_directories_of_its_own() {
    let lab = Lab::new("ok");
    assert_eq!(
        lab.service.report(),
        CodexMachineReport {
            unavailable_reason: None,
            instances: vec![]
        }
    );
    let id = lab
        .ask(Action::Add {
            name: format!("  {NAME} "),
        })
        .await
        .unwrap();
    assert!(shared::is_codex_instance_id(&id));
    let report = lab.report(&id);
    assert_eq!(report.name, NAME);
    assert_eq!(report.state, SignInState::SignedOut);
    assert_eq!((report.running_tabs, report.pending), (0, None));

    let root = lab.codex.root();
    let found = lab.service.paths(&id).unwrap();
    assert_eq!(found.home, root.join(&id).join("home"));
    assert_eq!(found.sqlite, root.join(&id).join("sqlite"));
    for dir in [&root, &root.join(&id), &found.home, &found.sqlite] {
        assert_eq!(mode_of(dir), 0o700, "{}", dir.display());
    }
    for file in [root.join("instances.json"), found.home.join("config.toml")] {
        assert_eq!(mode_of(&file), 0o600, "{}", file.display());
    }
    assert_eq!(
        fs::read_to_string(found.home.join("config.toml")).unwrap(),
        "cli_auth_credentials_store = \"file\"\n\n[features]\ndaemon_auto_start = false\n"
    );

    // The next daemon finds it, under the same id.
    let next = lab.codex.service();
    assert_eq!(next.report(), lab.service.report());
    lab.finish().await;
}

#[tokio::test]
async fn names_and_the_number_of_instances_are_limited() {
    let lab = Lab::new("ok");
    let id = lab.add().await;
    let add = |name: &str| Action::Add { name: name.into() };
    let taken = "zoo-005 already has a Codex login with that name. Choose another name.";
    assert_eq!(lab.ask(add("TEAM LOGIN")).await, Err(taken.into()));
    for refused in ["", " ", "default", "two\nlines", &"n".repeat(41)] {
        assert!(lab.ask(add(refused)).await.is_err(), "{refused:?}");
    }

    let rename = |id: &str, name: &str| Action::Rename {
        instance_id: id.into(),
        name: name.into(),
    };
    let other = lab.ask(add("Other")).await.unwrap();
    assert_eq!(
        lab.ask(rename(&other, "team Login")).await,
        Err(taken.into())
    );
    // Its own name in other letters is free.
    assert_eq!(lab.ask(rename(&id, "team Login")).await, Ok(id.clone()));
    assert_eq!(lab.report(&id).name, "team Login");
    assert!(lab.ask(rename(&id, "Default")).await.is_err());
    for unknown in ["0123456789ab", "../../../.codex", ""] {
        assert_eq!(
            lab.ask(rename(unknown, "New")).await,
            Err("This Codex login no longer exists on zoo-005.".into())
        );
        assert!(lab.ask(delete(unknown)).await.is_err());
        assert!(lab.sign_out(unknown).await.is_err());
        assert!(lab.cancel(unknown).await.is_err());
    }

    for number in 3..=20 {
        lab.ask(add(&format!("Login {number}"))).await.unwrap();
    }
    assert_eq!(
        lab.ask(add("One more")).await,
        Err("zoo-005 already has 20 Codex logins, the most it can keep. Delete one first.".into())
    );
    assert_eq!(lab.service.report().instances.len(), 20);
    lab.finish().await;
}

#[tokio::test]
async fn a_repeated_request_gets_its_first_answer_and_does_nothing() {
    let lab = Lab::new("ok");
    let add = |name: &str| Action::Add { name: name.into() };
    let first = ask(&lab.service, "one", None, add("First")).await;
    assert_eq!(ask(&lab.service, "one", None, add("First")).await, first);
    assert_eq!(lab.service.report().instances.len(), 1);

    let refused = ask(&lab.service, "two", None, add("first")).await;
    assert!(refused.is_err());
    // Not even when it would be accepted now.
    ask(&lab.service, "three", None, delete(&first.unwrap()))
        .await
        .unwrap();
    eventually("the deletion", || {
        lab.service.report().instances.is_empty().then_some(())
    })
    .await;
    assert_eq!(ask(&lab.service, "two", None, add("first")).await, refused);

    // Only the last hundred are remembered.
    for number in 0..100 {
        let _ = ask(&lab.service, &format!("n{number}"), None, add("")).await;
    }
    assert!(ask(&lab.service, "two", None, add("first")).await.is_ok());
    lab.finish().await;
}

// ---- Where they are kept ----------------------------------------------------

#[test]
fn a_network_home_cannot_keep_instances() {
    let dirs = tempfile::tempdir().unwrap();
    let (durable, config) = (dirs.path().join("durable"), dirs.path().join("config"));
    fs::create_dir(&durable).unwrap();
    fs::create_dir(&config).unwrap();
    let select = |durable: Option<&Path>, local: bool| {
        let durable = durable.map_or(Durable::NotUsed, |dir| Durable::InOrder(dir.into()));
        Storage::select(durable, Some(config.clone()), move |_| Ok(local))
    };
    let unavailable = Err(Unavailable::NoPrivateStorage);
    assert!(select(None, true).is_ok());
    assert_eq!(select(None, false), unavailable);
    // The provisioned directory is on the machine's own disk whatever the
    // configuration is on, and comes first.
    assert_eq!(select(Some(&durable), false), select(Some(&durable), true));
    assert_ne!(select(Some(&durable), true), select(None, true));
    // A disk that cannot be asked is not taken for a local one.
    let unknown = Storage::select(Durable::NotUsed, Some(config.clone()), |_| {
        Err(std::io::Error::other("no answer"))
    });
    assert_eq!(unknown, unavailable);
    let nowhere = Storage::select(Durable::NotUsed, None, |_| Ok(true));
    assert_eq!(nowhere, unavailable);
    // Looking creates nothing.
    assert!(fs::read_dir(&config).unwrap().next().is_none());
}

/// Otherwise a login could leave everybody's sight and stay on the disk.
#[test]
fn a_machine_keeps_the_directory_that_has_its_list() {
    let dirs = tempfile::tempdir().unwrap();
    let made = |name: &str| {
        let dir = dirs.path().canonicalize().unwrap().join(name);
        fs::create_dir(&dir).unwrap();
        dir
    };
    let (durable, config) = (made("durable"), made("config"));
    let select = |durable: Durable| Storage::select(durable, Some(config.clone()), |_| Ok(true));
    let in_order = || Durable::InOrder(durable.clone());
    let not_in_order = || Durable::NotInOrder(durable.clone());

    let first = select(not_in_order()).unwrap();
    assert_eq!(first.root(), config.join("codex"));
    let id = first.add(NAME, "here").ok().unwrap().id;
    // The machine is provisioned now. An empty list there changes nothing.
    assert_eq!(select(in_order()), Ok(first.clone()));
    let second = Storage::at(durable.join("codex"));
    let other = second.add(NAME, "here").ok().unwrap().id;
    second.take_off(&other).ok().unwrap();
    assert!(durable.join("codex/instances.json").exists());
    assert_eq!(select(in_order()), Ok(first.clone()));

    // Both have some, however that came about. That is said, and nothing is
    // taken from one to the other.
    second.add(NAME, "here").ok().unwrap();
    let chosen = select(in_order()).unwrap();
    assert_eq!(chosen.root(), second.root());
    assert_eq!(chosen.left_out.as_deref(), Some(first.root()));
    assert_eq!(chosen.list().ok().unwrap().len(), 1);

    // The other way round: a directory that is not in order for a while is
    // not replaced by an empty one, or by an older one.
    assert_eq!(select(not_in_order()), Err(Unavailable::NotPrivate));
    first.take_off(&id).ok().unwrap();
    assert_eq!(select(not_in_order()), Err(Unavailable::NotPrivate));

    // Nobody can say that a list has no instances when it cannot be read.
    fs::write(durable.join("codex/instances.json"), "no list").unwrap();
    let chosen = select(in_order()).unwrap();
    assert_eq!(chosen.root(), second.root());
    assert!(chosen.list().is_err());
}

#[tokio::test]
async fn a_machine_with_instances_in_two_places_says_so_in_its_log() {
    let log = CapturedLog::start();
    let dirs = tempfile::tempdir().unwrap();
    let mut storage = Storage::at(dirs.path().join("used"));
    storage.left_out = Some(dirs.path().join("left-out"));
    testing::service_on(Ok(storage)).take_charge();
    let log = log.text();
    assert!(
        log.contains("in two places") && log.contains("left-out"),
        "{log}"
    );
}

#[tokio::test]
async fn a_machine_without_private_storage_says_what_to_do() {
    let service = testing::service_on(Err(Unavailable::NoPrivateStorage));
    service.take_charge();
    let reason = format!(
        "test-host has no private local storage for Codex instances. Create /var/lib/apas/users/{} on it as the APAS runbook describes.",
        unsafe { libc::getuid() }
    );
    let report = service.report();
    assert_eq!(report.unavailable_reason.as_ref(), Some(&reason));
    assert!(report.instances.is_empty());
    let add = Action::Add { name: NAME.into() };
    assert_eq!(ask(&service, "1", None, add).await, Err(reason));
}

#[tokio::test]
async fn an_open_or_symlinked_root_is_refused_and_not_repaired() {
    let codex = StandIn::new("ok");
    let elsewhere = codex.path("elsewhere");
    fs::create_dir(&elsewhere).unwrap();
    fs::set_permissions(&elsewhere, fs::Permissions::from_mode(0o700)).unwrap();
    symlink(&elsewhere, codex.root()).unwrap();
    let refused = |service: &Service| {
        let reason = service.report().unavailable_reason;
        reason.is_some_and(|reason| reason.contains("is not private to its owner"))
    };
    let service = codex.service();
    assert!(refused(&service));
    let add = Action::Add { name: NAME.into() };
    assert!(ask(&service, "1", None, add.clone()).await.is_err());
    assert!(fs::read_dir(&elsewhere).unwrap().next().is_none());

    fs::remove_file(codex.root()).unwrap();
    fs::create_dir(codex.root()).unwrap();
    fs::set_permissions(codex.root(), fs::Permissions::from_mode(0o750)).unwrap();
    assert!(refused(&codex.service()));
    assert_eq!(mode_of(&codex.root()), 0o750);

    // Once it is put right, the running daemon takes it up.
    fs::set_permissions(codex.root(), fs::Permissions::from_mode(0o700)).unwrap();
    eventually("the machine to be available", || {
        service.report().unavailable_reason.is_none().then_some(())
    })
    .await;
    assert!(ask(&service, "2", None, add).await.is_ok());
}

#[tokio::test]
async fn a_list_that_cannot_be_read_is_left_as_it_is() {
    let lab = Lab::new("ok");
    let id = lab.add().await;
    let list = lab.codex.root().join("instances.json");
    let good = fs::read_to_string(&list).unwrap();
    for bad in [
        format!("{NAME} is no JSON"),
        // An id that leads out of the root, and one that is there twice.
        good.replace(&id, "../../elsewhere"),
        good.replace(
            "[",
            &format!(
                "[{},",
                good.trim()
                    .trim_start_matches("{\n  \"instances\": [")
                    .trim_end_matches("]\n}")
                    .trim()
            ),
        ),
    ] {
        fs::write(&list, &bad).unwrap();
        let next = lab.codex.service();
        let report = next.report();
        assert_eq!(
            report.unavailable_reason.as_deref(),
            Some(
                "The list of Codex instances on zoo-005 cannot be read. Nothing was changed in it."
            ),
            "{bad}"
        );
        assert!(ask(&next, "1", None, delete(&id)).await.is_err());
        assert_eq!(fs::read_to_string(&list).unwrap(), bad);
        // Its tabs do not say that it is gone, because it is not.
        for service in [&next, &lab.codex.bystander()] {
            let refused = service.begin_launch(&id, Uuid::new_v4(), 1).unwrap_err();
            assert_eq!(refused, UNAVAILABLE_STATUS);
        }
        next.stop().await;
    }
    fs::write(&list, good).unwrap();
    lab.finish().await;
}

#[tokio::test]
async fn a_list_that_cannot_be_read_for_a_while_loses_no_tab() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    lab.service.stop().await;
    let list = lab.codex.root().join("instances.json");
    let good = fs::read_to_string(&list).unwrap();
    let service = lab.codex.bystander();
    let (_, lease) = service.begin_launch(&id, Uuid::new_v4(), 1).unwrap();
    let (_, ends_meanwhile) = service.begin_launch(&id, Uuid::new_v4(), 2).unwrap();
    for _ in 0..2 {
        fs::write(&list, "no list").unwrap();
        assert!(!service.is_usable(&id));
        fs::write(&list, &good).unwrap();
        assert!(service.is_usable(&id));
        assert_eq!(service.running_tabs(&id), 2);
    }
    fs::write(&list, "no list").unwrap();
    assert!(!service.is_usable(&id));
    drop(ends_meanwhile);
    fs::write(&list, &good).unwrap();
    assert!(service.is_usable(&id));
    assert_eq!(service.running_tabs(&id), 1);
    drop(lease);
    assert_eq!(service.running_tabs(&id), 0);
    lab.finish().await;
}

#[tokio::test]
async fn the_next_daemon_finishes_a_half_done_add_or_delete() {
    let lab = Lab::new("ok");
    let kept = lab.add().await;
    let gone = lab
        .ask(Action::Add {
            name: "Gone".into(),
        })
        .await
        .unwrap();
    lab.service.stop().await;
    let root = lab.codex.root();
    // It ended between the rename and the list.
    fs::rename(root.join(&gone), root.join(format!(".deleting-{gone}"))).unwrap();
    fs::create_dir_all(root.join(".adding-0123456789ab/home")).unwrap();
    fs::write(root.join(".writing-abc"), "half a list").unwrap();

    let next = lab.codex.service();
    let left: Vec<_> = next.report().instances;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].instance_id, kept);
    let mut names: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    let mut wanted = vec![kept, "instances.json".into(), "instances.lock".into()];
    wanted.sort();
    assert_eq!(names, wanted);
    lab.finish().await;
}

// ---- Sign-in ----------------------------------------------------------------

#[tokio::test]
async fn a_sign_in_shows_its_code_and_then_the_login() {
    let (url, requests) = usage_server().await;
    let lab = Lab::with("ok", timings(), &url);
    let id = lab.add().await;
    let before = chrono::Utc::now();
    lab.start_sign_in(&id).await;
    let shown = lab
        .until(&id, |report| {
            let pending = report.pending.as_ref().expect("under way until approved");
            assert_eq!(pending.requested_by, lab.person);
            pending.code.is_some()
        })
        .await;
    let code = shown.pending.unwrap().code.unwrap();
    assert_eq!(code.user_code, USER_CODE);
    assert_eq!(
        code.verification_url,
        "https://auth.openai.com/codex/device"
    );
    let expires = chrono::DateTime::parse_from_rfc3339(&code.expires_at).unwrap();
    let minutes = expires.signed_duration_since(before).num_minutes();
    assert!((14..=16).contains(&minutes), "{minutes}");
    assert_eq!(shown.state, SignInState::SignedOut);
    // One at a time.
    let again = Action::SignIn {
        instance_id: id.clone(),
        notice: 1,
    };
    assert_eq!(
        lab.ask(again.clone()).await,
        Err("A sign-in to this Codex login is already under way.".into())
    );

    lab.codex.approve();
    let done = lab.until(&id, |report| report.limits.is_some()).await;
    assert_eq!(done.state, SignInState::SignedIn);
    assert_eq!(done.signed_in_by, Some(lab.person));
    assert!(done.signed_in_at.is_some());
    assert_eq!((done.pending, done.failure), (None, None));
    assert_eq!(
        done.account,
        Some(CodexAccountLabel {
            email: Some(EMAIL.into()),
            plan: Some("pro".into()),
        })
    );
    assert!(lab.service.is_usable(&id));
    let home = lab.service.paths(&id).unwrap();
    assert_eq!(
        fs::read_to_string(lab.codex.path("env")).unwrap(),
        format!(
            "{}\n{}\n[]\n[]\n",
            home.home.display(),
            home.sqlite.display()
        )
    );
    assert_eq!(
        lab.codex.calls(),
        [
            "args app-server",
            "initialize",
            "initialized",
            "account/login/start",
            "account/read"
        ]
    );
    // The limits were asked for once, with this login.
    let requests = requests.lock().unwrap().clone();
    assert_eq!(requests.len(), 1);
    assert!(requests[0].contains(&format!("Bearer {ACCESS_TOKEN}")));
    assert!(requests[0].contains("account-1"));
    assert_eq!(
        lab.ask(again).await,
        Err("This Codex login is already signed in. Sign it out first.".into())
    );

    // All of it is still known after a daemon restart.
    lab.service.stop().await;
    let known = lab.codex.service().report().instances.remove(0);
    assert_eq!(known.signed_in_by, Some(lab.person));
    assert_eq!(known.signed_in_at, done.signed_in_at);
    assert_eq!((known.account, known.limits), (done.account, done.limits));
    assert!(lab.log.text().contains("signed in to a Codex instance"));
    lab.finish().await;
}

#[tokio::test]
async fn a_failed_sign_in_says_why_to_the_person_who_asked() {
    let too_old = "Codex on zoo-005 is too old to sign in from APAS. Update Codex there.";
    for (mode, reason) in [
        // Codex's own words, without the code or control characters.
        (
            "refuses",
            "Codex could not sign in: code [code] [31mturned downby policy",
        ),
        ("not-stored", "Codex did not store the login in this instance's own file on zoo-005. Check cli_auth_credentials_store in its config.toml."),
        ("foreign", "Codex on zoo-005 gave a link that is not OpenAI's sign-in page. The sign-in was stopped."),
        ("old", too_old),
        ("older", too_old),
        ("dies", "Codex on zoo-005 ended before the sign-in was finished. Try again."),
    ] {
        let lab = Lab::new(mode);
        let id = lab.add().await;
        lab.codex.approve();
        lab.start_sign_in(&id).await;
        let report = lab.until_sign_in_ended(&id).await;
        assert_eq!(
            report.failure,
            Some(CodexSignInFailure {
                requested_by: lab.person,
                message: reason.into(),
            }),
            "{mode}"
        );
        assert_eq!(report.state, SignInState::SignedOut, "{mode}");
        assert_eq!(report.signed_in_by, None, "{mode}");
        assert!(!lab.service.is_usable(&id));

        // The next one starts afresh.
        lab.codex.set_mode("ok");
        lab.start_sign_in(&id).await;
        let report = lab.until(&id, |report| report.account.is_some()).await;
        assert_eq!(report.failure, None);
        lab.finish().await;
    }
}

#[tokio::test]
async fn codex_that_does_not_answer_or_is_not_there_ends_a_sign_in() {
    let quick = Timings {
        answer: Duration::from_millis(800),
        ..timings()
    };
    let lab = Lab::with("silent", quick, "http://127.0.0.1:9/");
    let id = lab.add().await;
    lab.start_sign_in(&id).await;
    let report = lab.until_sign_in_ended(&id).await;
    assert_eq!(
        report.failure.unwrap().message,
        "Codex on zoo-005 did not answer in time. Try again."
    );
    // The limit that ended it ended everything it had started.
    lab.codex.assert_nothing_runs().await;

    fs::remove_file(lab.codex.path("codex")).unwrap();
    lab.start_sign_in(&id).await;
    let report = lab.until_sign_in_ended(&id).await;
    assert_eq!(
        report.failure.unwrap().message,
        "Codex could not be started on zoo-005. Install it there, then try again."
    );
    lab.finish().await;
}

#[tokio::test]
async fn a_code_that_nobody_uses_expires() {
    let short = Timings {
        code_lifetime: Duration::from_millis(300),
        ..timings()
    };
    let lab = Lab::with("ok", short, "http://127.0.0.1:9/");
    let id = lab.add().await;
    lab.start_sign_in(&id).await;
    let report = lab.until_sign_in_ended(&id).await;
    assert_eq!(
        report.failure.unwrap().message,
        "The code expired. Get a new code."
    );
    assert_eq!(report.state, SignInState::SignedOut);
    // OpenAI is told not to take it any more.
    assert_eq!(lab.codex.calls().last().unwrap(), "account/login/cancel");
    lab.finish().await;
}

/// The server cancels a sign-in from before its restart whenever it hears of
/// one, which can be before Codex has given a code.
#[tokio::test]
async fn a_sign_in_can_be_cancelled_before_it_has_a_code() {
    for codex_was_asked in [false, true] {
        let lab = Lab::new("silent");
        let id = lab.add().await;
        lab.start_sign_in(&id).await;
        if codex_was_asked {
            eventually("Codex to be asked", || {
                (!lab.codex.calls().is_empty()).then_some(())
            })
            .await;
        }
        assert_eq!(lab.report(&id).pending.unwrap().code, None);
        let cancel = Action::CancelSignIn {
            instance_id: id.clone(),
        };
        lab.ask_as(None, cancel).await.unwrap();
        assert_eq!(lab.report(&id).pending, None);
        lab.until_sign_in_ended(&id).await;
        some_checks().await;
        let report = lab.report(&id);
        assert_eq!(
            (report.state, report.failure),
            (SignInState::SignedOut, None)
        );
        lab.codex.assert_nothing_runs().await;

        // The person starts again, thinks better of it, and starts again. The
        // page offers it as soon as the last one is off the report.
        lab.codex.set_mode("ok");
        lab.start_sign_in(&id).await;
        for _ in 0..3 {
            lab.until(&id, |report| {
                let pending = report.pending.as_ref();
                pending.is_some_and(|pending| pending.code.is_some())
            })
            .await;
            lab.cancel(&id).await.unwrap();
            lab.start_sign_in(&id).await;
        }
        lab.codex.approve();
        lab.until(&id, |report| report.account.is_some()).await;
        lab.finish().await;
    }
}

#[tokio::test]
async fn a_cancelled_sign_in_leaves_no_login_and_no_complaint() {
    // Also when it was approved in the same moment.
    for mode in ["ok", "late"] {
        let lab = Lab::new(mode);
        let id = lab.add().await;
        lab.start_sign_in(&id).await;
        lab.until(&id, |report| {
            report
                .pending
                .as_ref()
                .is_some_and(|pending| pending.code.is_some())
        })
        .await;
        lab.cancel(&id).await.unwrap();
        // The code is gone from the report at once.
        assert_eq!(lab.report(&id).pending, None);
        assert!(lab.cancel(&id).await.is_err(), "it is cancelled already");
        eventually("the sign-in to end", || {
            let calls = lab.codex.calls();
            let cancelled = calls.iter().any(|call| call == "account/login/cancel");
            (cancelled && !lab.service.has_processes()).then_some(())
        })
        .await;
        some_checks().await;
        let report = lab.report(&id);
        assert_eq!(report.failure, None, "{mode}");
        assert_eq!(report.state, SignInState::SignedOut, "{mode}");
        assert!(!lab.auth_file(&id).exists(), "{mode}");
        if mode == "late" {
            assert!(lab.codex.calls().contains(&"account/logout".into()));
        }
        // A new one may start.
        lab.codex.set_mode("ok");
        lab.start_sign_in(&id).await;
        lab.finish().await;
    }
}

#[tokio::test]
async fn a_sign_in_needs_a_person() {
    let lab = Lab::new("ok");
    let id = lab.add().await;
    let action = Action::SignIn {
        instance_id: id.clone(),
        notice: 1,
    };
    assert!(lab.ask_as(None, action).await.is_err());
    assert_eq!(lab.report(&id).pending, None);
    assert!(lab.codex.calls().is_empty());
    lab.finish().await;
}

#[test]
fn a_daemon_that_ends_forgets_the_sign_in_under_way() {
    let codex = StandIn::new("ok");
    let person = Uuid::new_v4();
    let runtime = || {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
    };
    let daemon = runtime();
    let id = daemon.block_on(async {
        let service = codex.service();
        let add = Action::Add { name: NAME.into() };
        let id = ask(&service, "1", Some(person), add).await.unwrap();
        let sign_in = Action::SignIn {
            instance_id: id.clone(),
            notice: 1,
        };
        ask(&service, "2", Some(person), sign_in).await.unwrap();
        eventually("the code", || {
            let pending = service.report().instances.remove(0).pending;
            pending.filter(|pending| pending.code.is_some())
        })
        .await;
        id
    });
    // Nothing gets to finish.
    drop(daemon);

    runtime().block_on(async {
        codex.assert_nothing_runs().await;
        let service = codex.service();
        let report = service.report().instances.remove(0);
        assert_eq!(report.instance_id, id);
        assert_eq!((report.pending, report.failure), (None, None));
        assert_eq!(report.state, SignInState::SignedOut);
        // The person starts again.
        codex.approve();
        let sign_in = Action::SignIn {
            instance_id: id.clone(),
            notice: 1,
        };
        ask(&service, "3", Some(person), sign_in).await.unwrap();
        eventually("the login", || service.is_usable(&id).then_some(())).await;
        service.stop().await;
        codex.assert_nothing_runs().await;
    });
}

// ---- Sign-out and delete ----------------------------------------------------

#[tokio::test]
async fn a_sign_out_waits_for_the_tabs_and_then_removes_the_login() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    let mut events = lab.service.subscribe();
    let (_, lease) = lab.service.begin_launch(&id, Uuid::new_v4(), 7).unwrap();
    assert_eq!(lab.report(&id).running_tabs, 1);

    lab.sign_out(&id).await.unwrap();
    let ended = InstanceEvent::Ended {
        instance_id: id.clone(),
        status: SIGNED_OUT_STATUS,
    };
    // Told again and again, for a tab that was only just starting. All that
    // time the sign-out waits: one that went on would stop telling.
    for _ in 0..20 {
        let told = tokio::time::timeout(Duration::from_secs(30), events.recv()).await;
        assert_eq!(told.expect("it still waits").unwrap(), ended);
    }
    // No other tab starts, and the login stays while the tab can use it.
    assert_eq!(
        lab.service
            .begin_launch(&id, Uuid::new_v4(), 8)
            .unwrap_err(),
        SIGNED_OUT_STATUS
    );
    assert!(!lab.service.is_usable(&id));
    assert!(lab.auth_file(&id).exists());
    assert!(!lab.codex.calls().contains(&"account/logout".into()));
    assert!(lab.sign_out(&id).await.is_err(), "it is under way");

    drop(lease);
    let report = lab
        .until(&id, |report| report.state == SignInState::SignedOut)
        .await;
    assert!(!lab.auth_file(&id).exists());
    assert_eq!(lab.codex.calls().last().unwrap(), "account/logout");
    assert_eq!((report.signed_in_by, report.signed_in_at), (None, None));
    assert_eq!((report.account, report.limits), (None, None));
    assert_eq!(report.failure, None);
    // The conversations stay.
    assert!(lab.service.paths(&id).unwrap().home.is_dir());
    eventually("the sign-out to end", || {
        (!lab.service.has_processes()).then_some(())
    })
    .await;
    // The server may also ask again by itself.
    let calls = lab.codex.calls().len();
    for requested_by in [Some(lab.person), None] {
        assert_eq!(
            lab.ask_as(requested_by, sign_out(&id)).await,
            Err("This Codex login is already signed out.".into())
        );
    }
    assert_eq!(lab.codex.calls().len(), calls);
    assert_eq!(lab.report(&id).failure, None);
    lab.finish().await;
}

#[tokio::test]
async fn a_tab_that_ends_late_cannot_bring_the_login_back() {
    let impatient = Timings {
        tabs: Duration::from_millis(200),
        ..timings()
    };
    let lab = Lab::with("ok", impatient, "http://127.0.0.1:9/");
    let id = lab.add_signed_in().await;
    let (_, lease) = lab.service.begin_launch(&id, Uuid::new_v4(), 7).unwrap();
    lab.sign_out(&id).await.unwrap();
    lab.until(&id, |report| report.state == SignInState::SignedOut)
        .await;
    assert_eq!(lab.report(&id).running_tabs, 1);

    // Its Codex refreshes the tokens it has in memory.
    fs::write(lab.auth_file(&id), "{}").unwrap();
    eventually("the login to be removed again", || {
        (!lab.auth_file(&id).exists()).then_some(())
    })
    .await;
    assert_eq!(lab.report(&id).state, SignInState::SignedOut);
    let sign_in = Action::SignIn {
        instance_id: id.clone(),
        notice: 1,
    };
    // A new login could be overwritten by the old one.
    assert!(lab.ask(sign_in.clone()).await.is_err());

    // Its last act.
    fs::write(lab.auth_file(&id), "{}").unwrap();
    drop(lease);
    eventually("the login to be removed again", || {
        (!lab.auth_file(&id).exists()).then_some(())
    })
    .await;
    some_checks().await;
    lab.ask(sign_in).await.unwrap();
    lab.until(&id, |report| report.account.is_some()).await;
    some_checks().await;
    assert!(lab.auth_file(&id).exists(), "the new login stays");
    lab.finish().await;
}

#[tokio::test]
async fn a_login_that_codex_leaves_behind_is_removed() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    // Someone turned Codex's background server on in this home.
    let server = lab.codex.root().join(&id).join("home/app-server-control");
    fs::create_dir(&server).unwrap();
    fs::write(server.join("app-server-control.sock"), "").unwrap();
    lab.codex.set_mode("keeps-login");
    lab.sign_out(&id).await.unwrap();
    lab.until(&id, |report| report.state == SignInState::SignedOut)
        .await;
    assert!(!lab.auth_file(&id).exists());
    let calls = lab.codex.calls();
    let stopped = calls
        .iter()
        .position(|call| call == "args app-server daemon stop");
    let logged_out = calls.iter().position(|call| call == "account/logout");
    assert!(stopped.is_some() && stopped < logged_out, "{calls:?}");

    // And with no Codex to ask at all.
    let id = lab
        .ask(Action::Add {
            name: "Another".into(),
        })
        .await
        .unwrap();
    fs::remove_file(lab.codex.path("codex")).unwrap();
    fs::write(lab.auth_file(&id), "{}").unwrap();
    lab.until(&id, |report| report.state == SignInState::SignedIn)
        .await;
    lab.sign_out(&id).await.unwrap();
    lab.until(&id, |report| report.state == SignInState::SignedOut)
        .await;
    assert!(!lab.auth_file(&id).exists());
    lab.finish().await;
}

#[tokio::test]
async fn a_login_that_cannot_be_removed_stays_signed_in_and_says_so() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    lab.codex.set_mode("keeps-login");
    // Nothing removes a directory in its place.
    fs::remove_file(lab.auth_file(&id)).unwrap();
    fs::create_dir(lab.auth_file(&id)).unwrap();
    lab.until(&id, |report| report.state == SignInState::SignedIn)
        .await;

    lab.sign_out(&id).await.unwrap();
    let report = lab.until(&id, |report| report.failure.is_some()).await;
    assert_eq!(report.state, SignInState::SignedIn);
    let failure = report.failure.unwrap();
    assert_eq!(failure.requested_by, lab.person);
    assert!(
        failure
            .message
            .starts_with("The stored login could not be removed from zoo-005 (")
            && failure.message.ends_with("). It is still signed in there."),
        "{}",
        failure.message
    );
    assert!(lab.service.is_usable(&id));

    // The server asks again with each report, and is held off.
    assert_eq!(
        lab.ask_as(None, sign_out(&id)).await,
        Err("This login could not be removed a moment ago.".into())
    );
    // A person is not.
    lab.ask(delete(&id)).await.unwrap();
    let report = lab
        .until(&id, |report| {
            let failure = report.failure.as_ref();
            failure.is_some_and(|failure| failure.message.contains("could not be deleted"))
        })
        .await;
    assert_eq!(report.state, SignInState::SignedIn);
    fs::remove_dir(lab.auth_file(&id)).unwrap();
    lab.finish().await;
}

#[tokio::test]
async fn a_deleted_instance_is_gone_with_its_directory() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    let mut events = lab.service.subscribe();
    lab.ask(delete(&id)).await.unwrap();
    eventually("the deletion", || {
        lab.service.report().instances.is_empty().then_some(())
    })
    .await;
    assert_eq!(
        events.recv().await.unwrap(),
        InstanceEvent::Ended {
            instance_id: id.clone(),
            status: MISSING_STATUS,
        }
    );
    assert!(!lab.codex.root().join(&id).is_dir());
    assert_eq!(lab.codex.calls().last().unwrap(), "account/logout");
    assert_eq!(
        lab.service
            .begin_launch(&id, Uuid::new_v4(), 1)
            .unwrap_err(),
        MISSING_STATUS
    );
    assert_eq!(lab.service.paths(&id), None);
    eventually("the list", || {
        (!list_of(&lab.codex).contains(&id)).then_some(())
    })
    .await;
    assert!(lab.codex.service().report().instances.is_empty());
    // The name is free again.
    lab.add().await;
    lab.finish().await;
}

#[tokio::test]
async fn a_deletion_ends_a_sign_in_and_outlasts_a_late_tab() {
    let impatient = Timings {
        tabs: Duration::from_millis(200),
        ..timings()
    };
    let lab = Lab::with("ok", impatient, "http://127.0.0.1:9/");
    let signing_in = lab.add().await;
    lab.start_sign_in(&signing_in).await;
    lab.until(&signing_in, |report| {
        report
            .pending
            .as_ref()
            .is_some_and(|pending| pending.code.is_some())
    })
    .await;
    lab.ask(delete(&signing_in)).await.unwrap();
    eventually("the deletion", || {
        lab.service.report().instances.is_empty().then_some(())
    })
    .await;
    lab.codex.assert_nothing_runs().await;

    let id = lab.add_signed_in().await;
    let (found, lease) = lab.service.begin_launch(&id, Uuid::new_v4(), 7).unwrap();
    lab.ask(delete(&id)).await.unwrap();
    eventually("the deletion", || {
        lab.service.report().instances.is_empty().then_some(())
    })
    .await;
    // Its Codex cannot write to the directory that is gone.
    let place = lab.codex.root().join(&id);
    fs::create_dir_all(&found.home).unwrap_err();
    // Should it have been quicker, that is removed.
    fs::remove_file(&place).unwrap();
    fs::create_dir_all(&found.home).unwrap();
    fs::write(found.home.join("auth.json"), "{}").unwrap();
    drop(lease);
    eventually("the rest to be removed", || place.is_file().then_some(())).await;
    lab.finish().await;
}

// ---- A daemon that ends on the way --------------------------------------------

fn a_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Sign in, ask for `closing`, let `until` pass, and end the daemon there. No
/// part of it gets to finish. The instance and the person who asked.
fn a_daemon_dies(
    codex: &StandIn,
    timings: Timings,
    closing: impl Fn(&str) -> Action,
    keep_a_tab: bool,
    until: impl Fn(&Service, &str) -> bool,
) -> (String, Uuid) {
    let person = Uuid::new_v4();
    let daemon = a_runtime();
    let id = daemon.block_on(async {
        let service = codex.service_with(timings, "http://127.0.0.1:9/");
        let add = Action::Add { name: NAME.into() };
        let id = ask(&service, "1", Some(person), add).await.unwrap();
        codex.approve();
        let sign_in = Action::SignIn {
            instance_id: id.clone(),
            notice: 1,
        };
        ask(&service, "2", Some(person), sign_in).await.unwrap();
        eventually("the login", || {
            let report = service.report().instances.remove(0);
            (report.account.is_some() && !service.has_processes()).then_some(())
        })
        .await;
        if keep_a_tab {
            let (_, lease) = service.begin_launch(&id, Uuid::new_v4(), 1).unwrap();
            std::mem::forget(lease);
        }
        ask(&service, "3", Some(person), closing(&id))
            .await
            .unwrap();
        eventually("the moment", || until(&service, &id).then_some(())).await;
        id
    });
    drop(daemon);
    (id, person)
}

/// The list as it is on the disk.
fn list_of(codex: &StandIn) -> String {
    fs::read_to_string(codex.root().join("instances.json")).unwrap()
}

/// From the acceptance on, no process starts a tab on `id`, and the next
/// daemon does what the last one did not.
fn the_next_daemon_finishes(codex: &StandIn, id: &str, status: &str) {
    codex.set_mode("ok");
    a_runtime().block_on(async {
        codex.assert_nothing_runs().await;
        let refused = |service: &Service| {
            let refused = service.begin_launch(id, Uuid::new_v4(), 1).unwrap_err();
            assert_eq!(refused, status);
            assert!(!service.is_usable(id));
        };
        // A project that runs without a daemon.
        refused(&codex.bystander());
        let service = codex.service();
        refused(&service);
        eventually("the rest", || {
            let list = list_of(codex);
            let login = codex.root().join(id).join("home/auth.json").exists();
            (!login && !list.contains("closing") && !list.contains("signed_in")).then_some(())
        })
        .await;
        let report = service.report().instances;
        if status == MISSING_STATUS {
            assert!(report.is_empty());
            assert!(!codex.root().join(id).is_dir());
            assert!(!list_of(codex).contains(id));
        } else {
            assert_eq!(report[0].state, SignInState::SignedOut);
            assert_eq!((report[0].signed_in_by, &report[0].failure), (None, &None));
        }
        refused(&service);
        service.stop().await;
        codex.assert_nothing_runs().await;
    });
}

#[test]
fn an_accepted_sign_out_or_deletion_survives_the_daemon() {
    type Asked = fn(&str) -> Action;
    let both: [(Asked, &str); 2] = [(sign_out, SIGNED_OUT_STATUS), (delete, MISSING_STATUS)];
    for (closing, status) in both {
        // It has only just been accepted, and waits for a tab.
        let codex = StandIn::new("ok");
        let (id, _) = a_daemon_dies(&codex, timings(), closing, true, |_, _| true);
        assert!(codex.root().join(&id).join("home/auth.json").exists());
        the_next_daemon_finishes(&codex, &id, status);

        // Codex is logging out.
        let codex = StandIn::new("silent-logout");
        let (id, _) = a_daemon_dies(&codex, timings(), closing, false, |_, _| {
            codex.calls().contains(&"account/logout".to_string())
        });
        the_next_daemon_finishes(&codex, &id, status);

        // The login is gone, and the list does not say so yet.
        let codex = StandIn::new("ok");
        let (id, _) = a_daemon_dies(&codex, timings(), closing, true, |_, _| true);
        let instance = codex.root().join(&id);
        fs::remove_file(instance.join("home/auth.json")).unwrap();
        the_next_daemon_finishes(&codex, &id, status);

        // A tab outlived it, and its Codex writes the login back when no
        // daemon looks.
        let codex = StandIn::new("ok");
        let impatient = Timings {
            tabs: Duration::from_millis(200),
            ..timings()
        };
        let (id, _) = a_daemon_dies(&codex, impatient, closing, true, |service, _| {
            let report = service.report().instances;
            report.is_empty() || report[0].state == SignInState::SignedOut
        });
        let instance = codex.root().join(&id);
        if instance.is_file() {
            // As if it had been quicker than what is put in its way.
            fs::remove_file(&instance).unwrap();
        }
        fs::create_dir_all(instance.join("home")).unwrap();
        fs::write(instance.join("home/auth.json"), "{}").unwrap();
        the_next_daemon_finishes(&codex, &id, status);
    }
}

/// The last daemon had closed a tab's terminal when it ended. Its pane host is
/// gone, so nothing says that its Codex still runs, and that one stores a
/// refreshed login on its way out.
#[test]
fn a_codex_that_ends_after_the_daemon_does_not_bring_the_login_back() {
    let codex = StandIn::new("ok");
    let (id, _) = a_daemon_dies(&codex, timings(), sign_out, true, |_, _| true);
    let login = codex.root().join(&id).join("home/auth.json");
    a_runtime().block_on(async {
        let settle = Duration::from_secs(2);
        let service = codex.service_with(
            Timings {
                settle,
                ..timings()
            },
            "http://127.0.0.1:9/",
        );
        eventually("the sign-out", || (!login.exists()).then_some(())).await;
        let removed = Instant::now();
        tokio::time::sleep(settle / 4).await;
        let list = list_of(&codex);
        // So a sign-in waits for it too.
        assert!(removed.elapsed() > settle / 2 || list.contains("closing"));
        fs::write(&login, "{}").unwrap();
        eventually("the end of it", || {
            assert!(!service.is_usable(&id), "a tab can start on it");
            (!list_of(&codex).contains("closing") && !login.exists()).then_some(())
        })
        .await;
        assert_eq!(service.report().instances[0].state, SignInState::SignedOut);
        service.stop().await;
    });
}

#[test]
fn a_deletion_survives_the_daemon_at_each_step_of_its_own() {
    for removed in [false, true] {
        let codex = StandIn::new("ok");
        let (id, _) = a_daemon_dies(&codex, timings(), delete, true, |_, _| true);
        let instance = codex.root().join(&id);
        // On its way out, or gone. Only the list still has it.
        let leaving = codex.root().join(format!(".deleting-{id}"));
        fs::rename(&instance, &leaving).unwrap();
        if removed {
            fs::remove_dir_all(&leaving).unwrap();
        }
        the_next_daemon_finishes(&codex, &id, MISSING_STATUS);
        assert!(!leaving.exists());
    }
}

#[test]
fn whoever_asked_hears_that_the_next_daemon_failed() {
    let codex = StandIn::new("ok");
    let (id, person) = a_daemon_dies(&codex, timings(), sign_out, true, |_, _| true);
    codex.set_mode("keeps-login");
    // Nothing removes a directory in its place.
    let login = codex.root().join(&id).join("home/auth.json");
    fs::remove_file(&login).unwrap();
    fs::create_dir(&login).unwrap();
    a_runtime().block_on(async {
        let service = codex.service();
        let failure = eventually("the failure", || {
            service.report().instances.remove(0).failure
        })
        .await;
        assert_eq!(failure.requested_by, person);
        assert!(failure.message.contains("It is still signed in there."));
        // It is over, so the login can be used, and it can be asked for again.
        assert!(service.is_usable(&id));
        eventually("the list", || {
            (!list_of(&codex).contains("closing")).then_some(())
        })
        .await;
        service.stop().await;
    });
}

#[tokio::test]
async fn a_disk_that_takes_nothing_keeps_no_login() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    // Nothing can be written beside the list any more.
    let root = lab.codex.root();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o500)).unwrap();
    lab.sign_out(&id).await.unwrap();
    let report = lab
        .until(&id, |report| report.state == SignInState::SignedOut)
        .await;
    assert_eq!(report.failure, None);
    assert!(!lab.auth_file(&id).exists());
    some_checks().await;
    assert!(list_of(&lab.codex).contains("signed_in_by"));
    assert_eq!(lab.log.text().matches("could not be saved").count(), 1);
    // The list learns of it when it can.
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    eventually("the list", || {
        (!list_of(&lab.codex).contains("signed_in_by")).then_some(())
    })
    .await;
    lab.finish().await;
}

#[tokio::test]
async fn a_deletion_that_the_list_does_not_take_is_still_one() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    let root = lab.codex.root();
    let (list, aside) = (root.join("instances.json"), lab.codex.path("aside"));
    // Neither read nor replaced.
    fs::rename(&list, &aside).unwrap();
    fs::create_dir_all(list.join("in the way")).unwrap();
    lab.ask(delete(&id)).await.unwrap();
    eventually("the deletion", || {
        let instances = lab.service.report().instances;
        assert!(instances.iter().all(|report| report.failure.is_none()));
        instances.is_empty().then_some(())
    })
    .await;
    assert!(!root.join(&id).is_dir());
    let gone = lab.service.begin_launch(&id, Uuid::new_v4(), 1);
    assert_eq!(gone.unwrap_err(), MISSING_STATUS);

    fs::remove_dir_all(&list).unwrap();
    fs::rename(&aside, &list).unwrap();
    assert!(list_of(&lab.codex).contains(&id));
    eventually("the list", || {
        (!list_of(&lab.codex).contains(&id)).then_some(())
    })
    .await;
    // The name is free again.
    lab.add().await;
    lab.finish().await;
}

#[tokio::test]
async fn a_sign_out_does_not_wait_for_ever_for_a_codex_of_its_own() {
    let impatient = Timings {
        quiet: Duration::from_millis(200),
        ..timings()
    };
    let lab = Lab::with("ok", impatient, "http://127.0.0.1:9/");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    some_checks().await;
    lab.service.never_quiet_for_test(&id);
    lab.sign_out(&id).await.unwrap();
    let report = lab
        .until(&id, |report| report.state == SignInState::SignedOut)
        .await;
    assert_eq!(report.failure, None);
    assert!(!lab.auth_file(&id).exists());
    // Whatever that one was, it may still write.
    fs::write(lab.auth_file(&id), "{}").unwrap();
    eventually("the login to be removed again", || {
        (!lab.auth_file(&id).exists()).then_some(())
    })
    .await;
    assert_eq!(lab.report(&id).state, SignInState::SignedOut);
    eventually("the sign-out to end", || {
        (!list_of(&lab.codex).contains("closing")).then_some(())
    })
    .await;
    // And it is over then.
    lab.start_sign_in(&id).await;
    lab.until(&id, |report| report.account.is_some()).await;
    lab.finish().await;
}

/// The Codex in a pane host that nobody has taken over has the login, too. It
/// hears of its end only when its terminal closes.
#[tokio::test]
async fn a_pane_host_of_nobody_ends_and_cannot_bring_the_login_back() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    lab.codex.hosts.store(1, Ordering::SeqCst);
    lab.sign_out(&id).await.unwrap();
    lab.until(&id, |report| report.state == SignInState::SignedOut)
        .await;
    assert_eq!(lab.codex.hosts.load(Ordering::SeqCst), 0, "it was ended");
    fs::write(lab.auth_file(&id), "{}").unwrap();
    eventually("the login to be removed again", || {
        (!lab.auth_file(&id).exists()).then_some(())
    })
    .await;
    assert_eq!(lab.report(&id).state, SignInState::SignedOut);
    lab.finish().await;
}

/// A link in place of a directory could lead to the machine's own login.
#[tokio::test]
async fn a_linked_or_open_directory_is_neither_used_nor_followed() {
    let lab = Lab::new("ok");
    let default_login = lab.codex.path("the-default-login");
    fs::create_dir(&default_login).unwrap();
    fs::set_permissions(&default_login, fs::Permissions::from_mode(0o700)).unwrap();
    fs::write(default_login.join("auth.json"), "{}").unwrap();

    let id = lab.add_signed_in().await;
    let home = lab.service.paths(&id).unwrap().home;
    fs::remove_dir_all(&home).unwrap();
    symlink(&default_login, &home).unwrap();
    // Also before the next check has seen it.
    assert_eq!(
        lab.service
            .begin_launch(&id, Uuid::new_v4(), 1)
            .unwrap_err(),
        SIGNED_OUT_STATUS
    );
    lab.until(&id, |report| report.state == SignInState::Unknown)
        .await;
    assert!(!lab.service.is_usable(&id));
    let sign_in = Action::SignIn {
        instance_id: id.clone(),
        notice: 1,
    };
    assert!(lab.ask(sign_in.clone()).await.is_err());
    let calls = lab.codex.calls().len();
    lab.sign_out(&id).await.unwrap();
    lab.until(&id, |report| report.failure.is_some()).await;
    lab.ask(delete(&id)).await.unwrap();
    eventually("the deletion", || {
        lab.service.report().instances.is_empty().then_some(())
    })
    .await;
    assert!(default_login.join("auth.json").exists());
    assert_eq!(lab.codex.calls().len(), calls, "Codex never ran on it");

    let id = lab.add_signed_in().await;
    let home = lab.service.paths(&id).unwrap().home;
    fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(lab.service.begin_launch(&id, Uuid::new_v4(), 1).is_err());
    fs::set_permissions(&home, fs::Permissions::from_mode(0o700)).unwrap();
    lab.until(&id, |report| report.state == SignInState::SignedIn)
        .await;
    assert!(lab.service.begin_launch(&id, Uuid::new_v4(), 1).is_ok());

    // Only the login is a link. Logging out would end the login it leads to,
    // so the link alone goes.
    fs::remove_file(home.join("auth.json")).unwrap();
    symlink(default_login.join("auth.json"), home.join("auth.json")).unwrap();
    assert!(lab.service.begin_launch(&id, Uuid::new_v4(), 1).is_err());
    let calls = lab.codex.calls().len();
    lab.sign_out(&id).await.unwrap();
    let report = lab
        .until(&id, |report| report.state == SignInState::SignedOut)
        .await;
    assert_eq!((report.signed_in_by, report.failure), (None, None));
    assert!(fs::symlink_metadata(home.join("auth.json")).is_err());
    assert!(default_login.join("auth.json").exists());
    assert_eq!(lab.codex.calls().len(), calls, "Codex never ran on it");
    lab.finish().await;
}

/// To open the directory must not put a login beyond a sign-out, or hide whose
/// it is: the server signs out by that when somebody loses access.
#[tokio::test]
async fn a_directory_open_to_others_can_be_signed_out() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    let paths = lab.service.paths(&id).unwrap();
    let instance = paths.home.parent().unwrap().to_path_buf();
    // Which one, how far, and whether Codex may run on what is in there.
    for (dir, mode, codex_runs) in [
        (&paths.home, 0o755, true),
        (&instance, 0o750, true),
        (&instance, 0o000, true),
        (&paths.sqlite, 0o777, false),
    ] {
        let was = lab.report(&id);
        fs::set_permissions(dir, fs::Permissions::from_mode(mode)).unwrap();
        let report = lab
            .until(&id, |report| report.state == SignInState::Unknown)
            .await;
        assert_eq!(report.signed_in_by, Some(lab.person), "{mode:o}");
        assert_eq!(report.signed_in_at, was.signed_in_at);
        assert_eq!(report.account, was.account);
        assert_eq!(report.limits, None);
        assert!(!lab.service.is_usable(&id));
        assert!(lab.service.begin_launch(&id, Uuid::new_v4(), 1).is_err());

        // By the server, for somebody who lost access.
        let log_outs = |lab: &Lab| {
            let calls = lab.codex.calls();
            calls
                .iter()
                .filter(|call| *call == "account/logout")
                .count()
        };
        let before = log_outs(&lab);
        lab.ask_as(None, sign_out(&id)).await.unwrap();
        let report = lab
            .until(&id, |report| report.state == SignInState::SignedOut)
            .await;
        assert_eq!((report.signed_in_by, report.failure), (None, None));
        assert!(!lab.auth_file(&id).exists());
        assert_eq!(log_outs(&lab) - before, codex_runs as usize, "{mode:o}");
        for dir in [&instance, &paths.home, &paths.sqlite] {
            assert_eq!(mode_of(dir), 0o700);
        }
        // It can be used again.
        some_checks().await;
        lab.start_sign_in(&id).await;
        lab.until(&id, |report| report.account.is_some()).await;
        assert!(lab.service.is_usable(&id));
    }
    lab.finish().await;
}

// ---- Looking after the logins -----------------------------------------------

#[tokio::test]
async fn a_login_that_apas_did_not_make_belongs_to_nobody_known() {
    let lab = Lab::new("ok");
    let id = lab.add().await;
    // Someone signed in inside a tab.
    fs::write(lab.auth_file(&id), "{}").unwrap();
    let report = lab.until(&id, |report| report.account.is_some()).await;
    assert_eq!(report.state, SignInState::SignedIn);
    assert_eq!((report.signed_in_by, report.signed_in_at), (None, None));
    assert_eq!(report.account.unwrap().email.as_deref(), Some(EMAIL));
    assert!(lab.service.is_usable(&id));
    some_checks().await;
    let asked = |lab: &Lab| {
        let calls = lab.codex.calls();
        calls.iter().filter(|call| *call == "account/read").count()
    };
    assert_eq!(asked(&lab), 1, "once, not at every check");

    // And signed out there, which is final here too.
    fs::remove_file(lab.auth_file(&id)).unwrap();
    let report = lab
        .until(&id, |report| report.state == SignInState::SignedOut)
        .await;
    assert_eq!(report.account, None);
    assert_eq!(asked(&lab), 2, "once more, whether nobody is signed in");
    fs::write(lab.auth_file(&id), "{}").unwrap();
    eventually("it to be removed", || {
        (!lab.auth_file(&id).exists()).then_some(())
    })
    .await;
    assert_eq!(asked(&lab), 2);
    lab.finish().await;
}

/// Another login in the same place, as `codex login` in a tab leaves it.
fn replace_login(lab: &Lab, id: &str) {
    let new = lab.auth_file(id).with_file_name("new");
    fs::write(&new, "{\"a\": 1}").unwrap();
    fs::rename(&new, lab.auth_file(id)).unwrap();
}

fn times_asked_whose(lab: &Lab) -> usize {
    let calls = lab.codex.calls();
    calls.iter().filter(|call| *call == "account/read").count()
}

const OTHER_EMAIL: &str = "other-person@example.com";

/// Codex refreshes a login every few days, and writes the file again.
#[tokio::test]
async fn a_refreshed_login_stays_that_persons() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    let (was, sign_in) = (lab.report(&id), sign_in_of(&lab.service, &id));
    for in_place in [false, true] {
        let asked = times_asked_whose(&lab);
        if in_place {
            fs::write(lab.auth_file(&id), "{\"refreshed\": true}").unwrap();
        } else {
            replace_login(&lab, &id);
        }
        eventually("Codex to be asked", || {
            // At no moment is it nobody's.
            assert_eq!(lab.report(&id), was);
            (times_asked_whose(&lab) > asked && !lab.service.has_processes()).then_some(())
        })
        .await;
        some_checks().await;
        assert_eq!(lab.report(&id), was);
        assert_eq!(
            times_asked_whose(&lab),
            asked + 1,
            "once, not at every check"
        );
        // A tab from before stays adoptable.
        assert_eq!(sign_in_of(&lab.service, &id), sign_in);
    }

    // While no daemon runs.
    lab.service.stop().await;
    replace_login(&lab, &id);
    let asked = times_asked_whose(&lab);
    let next = lab.codex.service();
    eventually("Codex to be asked", || {
        (times_asked_whose(&lab) > asked && !next.has_processes()).then_some(())
    })
    .await;
    some_checks().await;
    assert_eq!(next.report().instances, [was]);
    assert_eq!(sign_in_of(&next, &id), sign_in);
    next.stop().await;
    // It is known now, also to the next one.
    let asked = times_asked_whose(&lab);
    let next = lab.codex.service();
    some_checks().await;
    assert_eq!(times_asked_whose(&lab), asked);
    next.stop().await;
    lab.finish().await;
}

/// Our own Codex can be the one that refreshes it, by being asked.
#[tokio::test]
async fn a_codex_that_refreshes_when_asked_is_not_asked_for_ever() {
    let lab = Lab::new("refreshes");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    let (was, sign_in) = (lab.report(&id), sign_in_of(&lab.service, &id));
    // Asking at the sign-in refreshed it already, so it was looked into once.
    eventually("Codex to be asked", || {
        (times_asked_whose(&lab) == 4 && !lab.service.has_processes()).then_some(())
    })
    .await;
    some_checks().await;
    let asked = times_asked_whose(&lab);
    assert_eq!(asked, 4);
    replace_login(&lab, &id);
    eventually("Codex to be asked", || {
        (times_asked_whose(&lab) >= asked + 3 && !lab.service.has_processes()).then_some(())
    })
    .await;
    some_checks().await;
    some_checks().await;
    assert_eq!(times_asked_whose(&lab), asked + 3);
    assert_eq!(lab.report(&id), was);
    assert_eq!(sign_in_of(&lab.service, &id), sign_in);
    lab.finish().await;
}

/// Otherwise the first person's name stays on it, and losing access signs the
/// second one out.
#[tokio::test]
async fn another_login_in_the_same_place_is_not_that_persons() {
    for (mode, email) in [("ok", Some(OTHER_EMAIL)), ("api-key", None)] {
        for daemon_runs in [true, false] {
            let lab = Lab::new("ok");
            let id = lab.add_signed_in().await;
            lab.until_sign_in_ended(&id).await;
            let sign_in = sign_in_of(&lab.service, &id);
            let (_, running) = lab.service.begin_launch(&id, Uuid::new_v4(), 7).unwrap();
            let asked = times_asked_whose(&lab);

            lab.codex.set_mode(mode);
            fs::write(lab.codex.path("email"), OTHER_EMAIL).unwrap();
            if !daemon_runs {
                lab.service.stop().await;
            }
            replace_login(&lab, &id);
            let service = if daemon_runs {
                lab.service.clone()
            } else {
                lab.codex.service()
            };
            let report = eventually("the person to be forgotten", || {
                let report = service.report().instances.remove(0);
                report.signed_in_by.is_none().then_some(report)
            })
            .await;
            assert_eq!(report.state, SignInState::SignedIn);
            assert_eq!(report.signed_in_at, None);
            let account = report.account;
            assert_eq!(account.and_then(|account| account.email).as_deref(), email);
            assert!(service.is_usable(&id));
            // A process from before has the login that is gone.
            let now = sign_in_of(&service, &id);
            assert_ne!(now, sign_in);
            assert_eq!(running.sign_in(), sign_in);

            // That is settled, here and for the next daemon.
            some_checks().await;
            let asked_since = times_asked_whose(&lab) - asked;
            assert_eq!(asked_since, 1);
            assert_eq!(sign_in_of(&service, &id), now);
            service.stop().await;
            let next = lab.codex.service();
            assert_eq!(next.report().instances[0].signed_in_by, None);
            assert_eq!(sign_in_of(&next, &id), now);
            next.stop().await;
            drop(running);
            lab.finish().await;
        }
    }
}

/// Codex refreshed the login, and cannot say whose it is just now: it is being
/// updated, is too old, hangs. That is no other login.
#[tokio::test]
async fn no_answer_is_not_another_login() {
    let ways = [
        "no-account",
        "old-account",
        "sees-nothing",
        "silent-account",
        "no program",
    ];
    for way in ways {
        let quick = || Timings {
            // As long as a sign-in on a loaded machine takes, except for the
            // way that is about this.
            answer: match way {
                "silent-account" => Duration::from_millis(500),
                _ => timings().answer,
            },
            ..timings()
        };
        let lab = Lab::new("ok");
        let id = lab.add_signed_in().await;
        lab.until_sign_in_ended(&id).await;
        let (was, sign_in) = (lab.report(&id), sign_in_of(&lab.service, &id));
        lab.service.stop().await;

        let program = lab.codex.path("codex");
        let breaks = || match way {
            "no program" => fs::rename(&program, lab.codex.path("aside")).unwrap(),
            mode => lab.codex.set_mode(mode),
        };
        let works = || match way {
            "no program" => fs::rename(lab.codex.path("aside"), &program).unwrap(),
            _ => lab.codex.set_mode("ok"),
        };
        let nothing_changes = |service: &Service, times: usize| {
            let (service, id, sign_in, was) =
                (service.clone(), id.clone(), sign_in.clone(), was.clone());
            let asked = times_asked_whose(&lab);
            let lab = &lab;
            async move {
                eventually("Codex to be asked again and again", || {
                    assert_eq!(service.report().instances, [was.clone()], "{way}");
                    let more = times_asked_whose(lab) - asked;
                    (way == "no program" || more >= times).then_some(())
                })
                .await;
                some_checks().await;
                assert_eq!(service.report().instances, [was], "{way}");
                assert_eq!(sign_in_of(&service, &id), sign_in, "{way}");
            }
        };

        let service = lab.codex.service_with(quick(), "http://127.0.0.1:9/");
        breaks();
        replace_login(&lab, &id);
        nothing_changes(&service, 4).await;
        service.stop().await;
        // The next daemon knows that this is still to be asked.
        let service = lab.codex.service_with(quick(), "http://127.0.0.1:9/");
        nothing_changes(&service, 1).await;
        works();
        let asked = times_asked_whose(&lab);
        eventually("Codex to be asked once more", || {
            (times_asked_whose(&lab) > asked && !service.has_processes()).then_some(())
        })
        .await;
        some_checks().await;
        let settled = times_asked_whose(&lab);
        some_checks().await;
        some_checks().await;
        assert_eq!(times_asked_whose(&lab), settled, "{way}: it is settled");
        assert_eq!(service.report().instances, [was.clone()]);
        assert_eq!(sign_in_of(&service, &id), sign_in);

        // Now it was somebody else's login. That shows when Codex can say so.
        breaks();
        fs::write(lab.codex.path("email"), OTHER_EMAIL).unwrap();
        replace_login(&lab, &id);
        nothing_changes(&service, 2).await;
        works();
        let report = eventually("the person to be forgotten", || {
            let report = service.report().instances.remove(0);
            report.signed_in_by.is_none().then_some(report)
        })
        .await;
        assert_eq!(report.state, SignInState::SignedIn);
        let account = report.account.unwrap();
        assert_eq!(account.email.as_deref(), Some(OTHER_EMAIL));
        assert_ne!(sign_in_of(&service, &id), sign_in);
        service.stop().await;
        lab.finish().await;
    }
}

/// Otherwise an account that Codex cannot name would start a process every
/// five seconds for ever.
#[tokio::test]
async fn codex_is_asked_less_and_less_often() {
    let real = Timings::default();
    let mut wait = Duration::ZERO;
    let waits = std::iter::from_fn(|| {
        wait = real.next_wait(wait);
        Some(wait.as_secs())
    });
    assert_eq!(waits.take(6).collect::<Vec<_>>(), [5, 10, 20, 40, 60, 60]);

    let slower = Timings {
        ask_rarely: Duration::from_secs(600),
        ..timings()
    };
    let lab = Lab::with("ok", slower, "http://127.0.0.1:9/");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    lab.codex.set_mode("no-account");
    let asked = times_asked_whose(&lab);
    replace_login(&lab, &id);
    // At 0, 50, 150, 350, 750 and 1550 milliseconds at the earliest.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let more = times_asked_whose(&lab) - asked;
    assert!((1..=5).contains(&more), "{more} times");
    lab.finish().await;
}

/// Nobody waits a minute for what can be asked now.
#[tokio::test]
async fn a_codex_that_answers_is_asked_what_was_left_open() {
    let hours = Duration::from_secs(3600);
    let patient = Timings {
        ask_again: hours,
        ask_rarely: hours,
        ..timings()
    };
    let lab = Lab::with("ok", patient, "http://127.0.0.1:9/");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    let was = lab.report(&id);
    let asked = times_asked_whose(&lab);
    lab.codex.set_mode("no-account");
    replace_login(&lab, &id);
    eventually("Codex to be asked", || {
        (times_asked_whose(&lab) > asked && !lab.service.has_processes()).then_some(())
    })
    .await;
    some_checks().await;
    assert_eq!(times_asked_whose(&lab), asked + 1);

    // A sign-in elsewhere shows that Codex works again.
    lab.codex.set_mode("ok");
    let other = Action::Add {
        name: "Another".into(),
    };
    let other = lab.ask(other).await.unwrap();
    lab.start_sign_in(&other).await;
    lab.until(&other, |report| report.account.is_some()).await;
    eventually("both to be asked about", || {
        (times_asked_whose(&lab) == asked + 3).then_some(())
    })
    .await;
    assert_eq!(lab.report(&id), was);
    lab.finish().await;
}

/// While nobody can say whose login it is, the person who is shown can end it,
/// and so can the server for them.
#[tokio::test]
async fn a_login_that_codex_cannot_name_can_be_signed_out() {
    for by_the_server in [false, true] {
        let lab = Lab::new("ok");
        let id = lab.add_signed_in().await;
        lab.until_sign_in_ended(&id).await;
        let asked = times_asked_whose(&lab);
        lab.codex.set_mode("silent-account");
        replace_login(&lab, &id);
        eventually("Codex to be asked", || {
            (times_asked_whose(&lab) > asked).then_some(())
        })
        .await;
        assert_eq!(lab.report(&id).signed_in_by, Some(lab.person));
        let person = (!by_the_server).then_some(lab.person);
        lab.ask_as(person, sign_out(&id)).await.unwrap();
        let report = lab
            .until(&id, |report| report.state == SignInState::SignedOut)
            .await;
        assert_eq!(report.signed_in_by, None);
        assert!(!lab.auth_file(&id).exists());
        lab.finish().await;
    }
}

// ---- After a sign-out -------------------------------------------------------

/// A Codex of this instance that nobody saw end stores the login that it has
/// in memory. Its home is made anew if need be, as Codex does.
fn a_late_codex_stores(codex: &StandIn, id: &str, email: &str) -> std::io::Result<()> {
    let home = codex.root().join(id).join("home");
    fs::create_dir_all(&home)?;
    let login = format!("{{\"email\":\"{email}\",\"tokens\":{{}}}}");
    fs::write(home.join("auth.json"), login)
}

async fn signed_out(lab: &Lab, id: &str) {
    lab.sign_out(id).await.unwrap();
    eventually("the end of the sign-out", || {
        let report = lab.report(id);
        assert_eq!(report.failure, None);
        let list = list_of(&lab.codex);
        (list.contains("signed_out") && !list.contains("closing")).then_some(())
    })
    .await;
    assert_eq!(lab.report(id).state, SignInState::SignedOut);
}

/// Nobody knows how long a Codex runs that nobody saw end.
#[tokio::test]
async fn a_sign_out_is_final() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    signed_out(&lab, &id).await;
    let login = lab.auth_file(&id);
    let asked = times_asked_whose(&lab);
    let refused = |service: &Service| {
        assert!(!service.is_usable(&id));
        let refused = service.begin_launch(&id, Uuid::new_v4(), 1);
        assert_eq!(refused.unwrap_err(), SIGNED_OUT_STATUS);
    };
    let is_removed = |service: Service| {
        let (refused, login) = (&refused, &login);
        async move {
            eventually("it to be removed", || {
                refused(&service);
                let report = service.report().instances.remove(0);
                assert_ne!(report.state, SignInState::SignedIn);
                assert_eq!((report.account, report.signed_in_by), (None, None));
                (!login.exists()).then_some(())
            })
            .await;
        }
    };
    for _ in 0..2 {
        a_late_codex_stores(&lab.codex, &id, EMAIL).unwrap();
        is_removed(lab.service.clone()).await;
    }
    // One that writes all the time.
    let writes = Arc::new(());
    let writer = {
        let (login, writes) = (login.clone(), Arc::downgrade(&writes));
        std::thread::spawn(move || {
            while writes.upgrade().is_some() {
                let _ = fs::write(&login, "{}");
            }
        })
    };
    let until = Instant::now() + Duration::from_secs(1);
    while Instant::now() < until {
        refused(&lab.service);
        assert_eq!(lab.report(&id).state, SignInState::SignedOut);
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    drop(writes);
    writer.join().unwrap();
    // Also by the next daemon, and nothing that runs without one uses it.
    lab.service.stop().await;
    a_late_codex_stores(&lab.codex, &id, EMAIL).unwrap();
    refused(&lab.codex.bystander());
    let next = lab.codex.service();
    is_removed(next.clone()).await;
    // One that cannot be removed is not used either, and not called signed out.
    fs::create_dir(&login).unwrap();
    eventually("the state to be unknown", || {
        refused(&next);
        let report = next.report().instances.remove(0);
        (report.state == SignInState::Unknown).then_some(())
    })
    .await;
    fs::remove_dir(&login).unwrap();
    eventually("it to be signed out", || {
        let report = next.report().instances.remove(0);
        (report.state == SignInState::SignedOut).then_some(())
    })
    .await;
    assert_eq!(times_asked_whose(&lab), asked, "nobody asks whose it is");
    next.stop().await;

    // A sign-in through APAS ends it.
    a_late_codex_stores(&lab.codex, &id, EMAIL).unwrap();
    let lab = Lab {
        service: lab.codex.service(),
        ..lab
    };
    lab.start_sign_in(&id).await;
    lab.until_sign_in_ended(&id).await;
    let report = lab.report(&id);
    assert_eq!(report.state, SignInState::SignedIn);
    assert_eq!(report.signed_in_by, Some(lab.person));
    assert!(report.account.is_some());
    some_checks().await;
    assert_eq!(lab.report(&id), report);
    assert!(lab.service.is_usable(&id));
    assert!(!list_of(&lab.codex).contains("signed_out"));
    lab.finish().await;
}

/// The next event, which has to come.
async fn told(events: &mut tokio::sync::broadcast::Receiver<InstanceEvent>) -> InstanceEvent {
    eventually("a tab to be told", || events.try_recv().ok()).await
}

fn state_of(service: &Service) -> SignInState {
    service.report().instances.remove(0).state
}

/// Codex's own `/logout` in one tab. The others have the login in memory.
#[tokio::test]
async fn a_logout_in_one_tab_ends_the_others_and_is_final() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    let mut events = lab.service.subscribe();
    let tabs = [1, 2].map(|pane_id| {
        let project = Uuid::new_v4();
        lab.service.begin_launch(&id, project, pane_id).unwrap().1
    });
    fs::remove_file(lab.auth_file(&id)).unwrap();
    // A tab that starts from now on finds no login, also before a check does.
    let too_late = lab.service.begin_launch(&id, Uuid::new_v4(), 3);
    assert_eq!(too_late.unwrap_err(), SIGNED_OUT_STATUS);
    // Until it is proved, and while the tabs run, it stays that person's. The
    // server ends it with their access by that.
    let report = lab
        .until(&id, |report| report.state != SignInState::SignedIn)
        .await;
    assert_eq!(report.state, SignInState::Unknown);
    assert_eq!(report.signed_in_by, Some(lab.person));
    let ended = InstanceEvent::Ended {
        instance_id: id.clone(),
        status: SIGNED_OUT_STATUS,
    };
    assert_eq!(told(&mut events).await, ended);
    let report = lab.report(&id);
    assert_eq!(report.state, SignInState::Unknown);
    assert_eq!(report.signed_in_by, Some(lab.person));
    // One that takes its time is told again.
    let [first, second] = tabs;
    drop(first);
    while events.try_recv().is_ok() {}
    assert_eq!(told(&mut events).await, ended);
    drop(second);
    let report = lab
        .until(&id, |report| report.state == SignInState::SignedOut)
        .await;
    assert_eq!((report.signed_in_by, report.account), (None, None));
    assert_eq!((report.failure, report.running_tabs), (None, 0));
    let list = || list_of(&lab.codex);
    eventually("the list", || {
        (list().contains("signed_out") && !list().contains("closing")).then_some(())
    })
    .await;

    // A login that comes back is none, for the next daemon too.
    let comes_back = |service: Service| {
        let (codex, id) = (&lab.codex, &id);
        async move {
            a_late_codex_stores(codex, id, EMAIL).unwrap();
            let login = codex.root().join(id).join("home/auth.json");
            eventually("it to be removed", || {
                assert_ne!(state_of(&service), SignInState::SignedIn);
                assert!(service.begin_launch(id, Uuid::new_v4(), 1).is_err());
                (!login.exists()).then_some(())
            })
            .await;
        }
    };
    comes_back(lab.service.clone()).await;
    lab.service.stop().await;
    let next = lab.codex.service();
    comes_back(next.clone()).await;
    next.stop().await;

    // Until somebody signs in through APAS.
    let lab = Lab {
        service: lab.codex.service(),
        ..lab
    };
    lab.start_sign_in(&id).await;
    lab.until(&id, |report| report.account.is_some()).await;
    assert!(lab.service.is_usable(&id));
    lab.finish().await;
}

/// Codex renews its login every few days: it renames a new file over it. An
/// older one empties the file and writes it again. If the disk is full then,
/// it stays empty. A tab goes on with what it has in memory.
///
/// This Codex says that nobody is signed in, as the real one does of a file
/// that is empty or that it cannot read. That alone proves nothing.
#[tokio::test]
async fn a_login_that_is_renewed_or_unreadable_ends_no_tab() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    lab.codex.set_mode("sees-nothing");
    let sign_in = sign_in_of(&lab.service, &id);
    let mut events = lab.service.subscribe();
    let (paths, _tab) = lab.service.begin_launch(&id, Uuid::new_v4(), 1).unwrap();
    let login = lab.auth_file(&id);
    let instance = paths.home.parent().unwrap().to_path_buf();
    let away = instance.with_file_name("away");

    for size in 0..20 {
        let new = login.with_file_name(".auth-new");
        fs::write(&new, "x".repeat(size)).unwrap();
        fs::rename(&new, &login).unwrap();
        fs::write(&login, "").unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
        fs::write(&login, "{}").unwrap();
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    // Not even without a file, when it is there again at the next look.
    for _ in 0..5 {
        fs::remove_file(&login).unwrap();
        std::thread::sleep(Duration::from_millis(1));
        fs::write(&login, "{}").unwrap();
        some_checks().await;
        assert_eq!(state_of(&lab.service), SignInState::SignedIn);
    }
    // For good: an empty file, one that nobody may read, a directory that is
    // open or that lets nobody in, and one that is not there, as when its disk
    // is not.
    fs::write(&login, "").unwrap();
    some_checks().await;
    fs::set_permissions(&login, fs::Permissions::from_mode(0o000)).unwrap();
    some_checks().await;
    for mode in [0o755, 0o000] {
        fs::set_permissions(&paths.home, fs::Permissions::from_mode(mode)).unwrap();
        some_checks().await;
        assert_eq!(state_of(&lab.service), SignInState::Unknown);
    }
    fs::set_permissions(&paths.home, fs::Permissions::from_mode(0o700)).unwrap();
    // Codex still starts without the first, and does not without its home.
    for directory in [&paths.sqlite, &instance] {
        fs::rename(directory, &away).unwrap();
        some_checks().await;
        assert_eq!(state_of(&lab.service), SignInState::Unknown);
        fs::rename(&away, directory).unwrap();
    }

    let report = lab
        .until(&id, |report| report.state == SignInState::SignedIn)
        .await;
    assert_eq!(report.signed_in_by, Some(lab.person));
    assert!(report.account.is_some());
    assert_eq!(report.running_tabs, 1);
    assert!(events.try_recv().is_err(), "no tab was told to end");
    assert_eq!(sign_in_of(&lab.service, &id), sign_in);
    assert!(!lab.codex.calls().contains(&"account/logout".into()));
    lab.finish().await;
}

/// The file is missing, and Codex does not say that nobody is signed in.
#[tokio::test]
async fn a_missing_login_without_a_proof_ends_nothing() {
    let ways = [
        "no-account",
        "old-account",
        "silent-account",
        "api-key",
        "other-provider",
        "no program",
    ];
    for way in ways {
        let lab = Lab::with(
            "ok",
            Timings {
                // Also for a silent one.
                answer: Duration::from_secs(3),
                ..timings()
            },
            "http://127.0.0.1:9/",
        );
        let id = lab.add_signed_in().await;
        lab.until_sign_in_ended(&id).await;
        let sign_in = sign_in_of(&lab.service, &id);
        let mut events = lab.service.subscribe();
        let (_, _tab) = lab.service.begin_launch(&id, Uuid::new_v4(), 1).unwrap();
        let login = lab.auth_file(&id);
        let kept = fs::read(&login).unwrap();
        let program = lab.codex.path("codex");
        let elsewhere = lab.codex.path("not-codex");
        if way == "no program" {
            fs::rename(&program, &elsewhere).unwrap();
        } else {
            lab.codex.set_mode(way);
        }
        let asked = times_asked_whose(&lab);
        fs::remove_file(&login).unwrap();
        if way == "no program" {
            some_checks().await;
        } else {
            eventually("Codex to be asked more than once", || {
                (times_asked_whose(&lab) > asked + 1).then_some(())
            })
            .await;
        }
        let report = lab.report(&id);
        assert_eq!(report.state, SignInState::Unknown, "{way}");
        assert_eq!(report.signed_in_by, Some(lab.person), "{way}");
        assert_eq!(report.running_tabs, 1);
        assert!(events.try_recv().is_err(), "{way}: no tab was told to end");
        // The new login would meet the one that the tab still has.
        let refused = lab
            .ask(Action::SignIn {
                instance_id: id.clone(),
                notice: 1,
            })
            .await;
        assert!(refused.unwrap_err().contains("is still ending"), "{way}");

        // It is there again: nothing was lost.
        fs::write(&login, &kept).unwrap();
        lab.until(&id, |report| report.state == SignInState::SignedIn)
            .await;
        assert_eq!(sign_in_of(&lab.service, &id), sign_in, "{way}");

        // It is missing again, and the next daemon does not know since when.
        fs::remove_file(&login).unwrap();
        lab.until(&id, |report| report.state == SignInState::Unknown)
            .await;
        lab.service.stop().await;
        assert!(events.try_recv().is_err(), "{way}: no tab was told to end");
        if way == "no program" {
            fs::rename(&elsewhere, &program).unwrap();
        }
        lab.codex.set_mode("ok");
        let next = lab.codex.service();
        assert_eq!(state_of(&next), SignInState::Unknown);
        eventually("the sign-out", || {
            (state_of(&next) == SignInState::SignedOut).then_some(())
        })
        .await;
        next.stop().await;
        lab.finish().await;
    }
}

/// Codex saw no login, and there is one when it says so. It is asked only after
/// three checks in a row found none.
#[tokio::test]
async fn a_login_that_is_back_when_codex_answers_ends_nothing() {
    let check = Duration::from_millis(400);
    let timings = Timings { check, ..timings() };
    let lab = Lab::with("ok", timings, "http://127.0.0.1:9/");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    lab.codex.set_mode("hesitates");
    let mut events = lab.service.subscribe();
    let (_, _tab) = lab.service.begin_launch(&id, Uuid::new_v4(), 1).unwrap();
    let login = lab.auth_file(&id);
    let kept = fs::read(&login).unwrap();
    let asked = times_asked_whose(&lab);
    let missing = Instant::now();
    fs::remove_file(&login).unwrap();
    eventually("Codex to be asked", || {
        (times_asked_whose(&lab) > asked).then_some(())
    })
    .await;
    assert!(missing.elapsed() >= check * 2);
    fs::write(&login, &kept).unwrap();
    fs::write(lab.codex.path("go"), "").unwrap();
    lab.until_sign_in_ended(&id).await;
    let report = lab
        .until(&id, |report| report.state == SignInState::SignedIn)
        .await;
    assert_eq!(report.signed_in_by, Some(lab.person));
    tokio::time::sleep(check * 2).await;
    assert!(events.try_recv().is_err(), "no tab was told to end");
    lab.finish().await;
}

/// Their access ends right after somebody's `/logout`: the server asks for a
/// sign-out of a login that is not there any more, but another tab has it.
#[tokio::test]
async fn access_that_ends_after_a_logout_ends_the_other_tabs() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    // So that only the request can end them.
    lab.codex.set_mode("other-provider");
    let mut events = lab.service.subscribe();
    let (_, tab) = lab.service.begin_launch(&id, Uuid::new_v4(), 1).unwrap();
    fs::remove_file(lab.auth_file(&id)).unwrap();
    assert_eq!(
        lab.ask_as(None, sign_out(&id)).await.as_deref(),
        Ok(id.as_str())
    );
    let InstanceEvent::Ended { status, .. } = told(&mut events).await;
    assert_eq!(status, SIGNED_OUT_STATUS);
    drop(tab);
    lab.until(&id, |report| report.state == SignInState::SignedOut)
        .await;
    assert!(list_of(&lab.codex).contains("signed_out"));
    // Now there is nothing left to end, and the server hears that.
    assert_eq!(
        lab.ask_as(None, sign_out(&id)).await.unwrap_err(),
        "This Codex login is already signed out."
    );
    lab.finish().await;
}

#[tokio::test]
async fn an_instance_that_never_had_a_login_is_simply_signed_out() {
    let lab = Lab::new("ok");
    let id = lab.add().await;
    let mut events = lab.service.subscribe();
    some_checks().await;
    assert_eq!(lab.report(&id).state, SignInState::SignedOut);
    assert_eq!(
        lab.ask_as(None, sign_out(&id)).await.unwrap_err(),
        "This Codex login is already signed out."
    );
    assert!(lab.codex.calls().is_empty(), "nobody asked Codex");
    // Nor while somebody signs in and the login is not there yet.
    lab.start_sign_in(&id).await;
    lab.until(&id, |report| {
        let pending = report.pending.as_ref();
        pending.is_some_and(|sign_in| sign_in.code.is_some())
    })
    .await;
    some_checks().await;
    assert_eq!(times_asked_whose(&lab), 0);
    lab.codex.approve();
    let report = lab.until(&id, |report| report.account.is_some()).await;
    assert_eq!(report.signed_in_by, Some(lab.person));
    assert!(events.try_recv().is_err());
    assert!(!list_of(&lab.codex).contains("signed_out"));
    lab.finish().await;
}

/// Nobody looks at the place of a deleted instance any more.
#[tokio::test]
async fn a_deleted_instance_leaves_no_place_for_a_login() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    lab.ask(delete(&id)).await.unwrap();
    let place = lab.codex.root().join(&id);
    let nothing_there = || {
        a_late_codex_stores(&lab.codex, &id, EMAIL).unwrap_err();
        assert_eq!(fs::read(&place).unwrap(), b"");
        assert_eq!(mode_of(&place), 0o600);
    };
    eventually("the end of the deletion", || {
        // It writes all the time.
        let _ = a_late_codex_stores(&lab.codex, &id, EMAIL);
        (!list_of(&lab.codex).contains(&id)).then_some(())
    })
    .await;
    nothing_there();
    some_checks().await;
    lab.service.stop().await;
    let next = lab.codex.service();
    some_checks().await;
    nothing_there();
    assert_eq!(next.report().instances, []);
    next.stop().await;
    lab.finish().await;
}

/// The earlier login is stored between the new one and the look at it.
#[tokio::test]
async fn a_sign_in_does_not_end_with_the_earlier_login() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    signed_out(&lab, &id).await;
    // Before the new login is stored: that replaces it.
    fs::write(lab.codex.path("email"), OTHER_EMAIL).unwrap();
    fs::remove_file(lab.codex.path("approved")).unwrap();
    lab.start_sign_in(&id).await;
    lab.until(&id, |report| {
        report
            .pending
            .as_ref()
            .is_some_and(|sign_in| sign_in.code.is_some())
    })
    .await;
    a_late_codex_stores(&lab.codex, &id, EMAIL).unwrap();
    some_checks().await;
    assert!(!lab.service.is_usable(&id));
    lab.codex.approve();
    let report = lab.until_sign_in_ended(&id).await;
    assert_eq!(report.state, SignInState::SignedIn);
    let email = |report: &CodexInstanceReport| report.account.clone()?.email;
    assert_eq!(email(&report).as_deref(), Some(OTHER_EMAIL));

    // After it.
    signed_out(&lab, &id).await;
    lab.codex.set_mode("overwritten");
    lab.start_sign_in(&id).await;
    let report = lab
        .until(&id, |report| {
            assert_ne!(report.state, SignInState::SignedIn);
            report.failure.is_some()
        })
        .await;
    let failure = report.failure.unwrap();
    assert_eq!(failure.requested_by, lab.person);
    assert!(failure.message.contains("Sign in again."));
    assert!(!lab.auth_file(&id).exists());
    // The next one is not disturbed.
    lab.codex.set_mode("ok");
    lab.start_sign_in(&id).await;
    let report = lab.until_sign_in_ended(&id).await;
    assert_eq!(report.signed_in_by, Some(lab.person));
    assert_eq!(email(&report).as_deref(), Some(OTHER_EMAIL));
    lab.finish().await;
}

/// It is stored over the new login at any later time.
#[tokio::test]
async fn an_earlier_login_that_comes_back_is_signed_out_again() {
    for daemon_runs in [true, false] {
        let lab = Lab::new("ok");
        let id = lab.add_signed_in().await;
        lab.until_sign_in_ended(&id).await;
        signed_out(&lab, &id).await;
        // The list does not keep the email of who is gone.
        assert!(!list_of(&lab.codex).contains(EMAIL));
        fs::write(lab.codex.path("email"), OTHER_EMAIL).unwrap();
        lab.start_sign_in(&id).await;
        lab.until_sign_in_ended(&id).await;
        let mut events = lab.service.subscribe();
        let (_, tab) = lab.service.begin_launch(&id, Uuid::new_v4(), 7).unwrap();

        if !daemon_runs {
            drop(tab);
            lab.service.stop().await;
            a_late_codex_stores(&lab.codex, &id, EMAIL).unwrap();
            let service = lab.codex.service();
            eventually("the sign-out", || {
                let report = service.report().instances.remove(0);
                assert_ne!(report.account.and_then(|a| a.email).as_deref(), Some(EMAIL));
                (report.state == SignInState::SignedOut).then_some(())
            })
            .await;
            service.stop().await;
            lab.finish().await;
            continue;
        }
        a_late_codex_stores(&lab.codex, &id, EMAIL).unwrap();
        let ended = eventually("the tab to be told", || events.try_recv().ok()).await;
        let InstanceEvent::Ended { status, .. } = ended;
        assert_eq!(status, SIGNED_OUT_STATUS);
        drop(tab);
        let report = lab
            .until(&id, |report| report.state == SignInState::SignedOut)
            .await;
        assert_eq!(report.failure.unwrap().requested_by, lab.person);
        assert!(!lab.auth_file(&id).exists());
        eventually("the end of it", || {
            (!list_of(&lab.codex).contains("closing")).then_some(())
        })
        .await;

        // Whoever was signed out can sign in here again, and Codex can then
        // refresh that login.
        fs::remove_file(lab.codex.path("email")).unwrap();
        lab.start_sign_in(&id).await;
        let was = lab.until_sign_in_ended(&id).await;
        assert_eq!(was.state, SignInState::SignedIn);
        let asked = times_asked_whose(&lab);
        a_late_codex_stores(&lab.codex, &id, EMAIL).unwrap();
        eventually("Codex to be asked", || {
            (times_asked_whose(&lab) > asked && !lab.service.has_processes()).then_some(())
        })
        .await;
        some_checks().await;
        assert_eq!(lab.report(&id), was);
        lab.finish().await;
    }
}

/// Nobody ever knew whose the first login was, and Codex could not read the
/// second one back.
#[tokio::test]
async fn a_new_login_that_was_not_confirmed_can_still_turn_out_to_be_the_earlier_one() {
    let lab = Lab::new("no-account");
    let id = lab.add().await;
    lab.codex.approve();
    let signs_in = || async {
        lab.start_sign_in(&id).await;
        lab.until_sign_in_ended(&id).await
    };
    let report = signs_in().await;
    assert_eq!(
        (report.state, report.account),
        (SignInState::SignedIn, None)
    );
    signed_out(&lab, &id).await;
    fs::write(lab.codex.path("email"), OTHER_EMAIL).unwrap();
    lab.codex.set_mode("only-mine");
    signs_in().await;
    let report = lab.until(&id, |report| report.account.is_some()).await;
    assert_eq!(report.state, SignInState::SignedIn);
    assert_eq!(report.signed_in_by, Some(lab.person));
    assert_eq!(report.account.unwrap().email.as_deref(), Some(OTHER_EMAIL));
    a_late_codex_stores(&lab.codex, &id, EMAIL).unwrap();
    lab.codex.set_mode("ok");
    lab.until(&id, |report| {
        report.state == SignInState::SignedOut && report.failure.is_some()
    })
    .await;

    eventually("the end of it", || {
        (!list_of(&lab.codex).contains("closing")).then_some(())
    })
    .await;

    // With no late one it is confirmed in the end.
    lab.codex.set_mode("only-mine");
    signs_in().await;
    lab.codex.set_mode("ok");
    eventually("the list to have the file", || {
        list_of(&lab.codex).contains("login_file").then_some(())
    })
    .await;
    assert_eq!(lab.report(&id).signed_in_by, Some(lab.person));
    lab.finish().await;
}

/// A daemon that ends while it asks has no answer, which is not one.
#[tokio::test]
async fn a_daemon_that_ends_forgets_nobody() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    let sign_in = sign_in_of(&lab.service, &id);
    lab.codex.set_mode("silent-account");
    let asked = times_asked_whose(&lab);
    replace_login(&lab, &id);
    eventually("Codex to be asked", || {
        (times_asked_whose(&lab) > asked).then_some(())
    })
    .await;
    lab.service.stop().await;
    assert_eq!(lab.report(&id).signed_in_by, Some(lab.person));
    lab.codex.set_mode("ok");
    let next = lab.codex.service();
    some_checks().await;
    let report = next.report().instances.remove(0);
    assert_eq!(report.signed_in_by, Some(lab.person));
    assert_eq!(sign_in_of(&next, &id), sign_in);
    next.stop().await;
    lab.finish().await;
}

/// What the lease of a tab started now says about the login.
fn sign_in_of(service: &Service, id: &str) -> String {
    let (_, lease) = service.begin_launch(id, Uuid::new_v4(), 1).unwrap();
    let sign_in = lease.sign_in().to_string();
    assert!(!format!("{lease:?}").contains(&sign_in));
    sign_in
}

#[tokio::test]
async fn a_lease_says_which_sign_in_it_is_for() {
    let lab = Lab::new("ok");
    let id = lab.add_signed_in().await;
    let first = sign_in_of(&lab.service, &id);
    assert_eq!(first.len(), 32);
    assert_eq!(sign_in_of(&lab.service, &id), first);
    // The next daemon knows it too.
    let next = lab.codex.service_with(timings(), "http://127.0.0.1:9/");
    assert_eq!(sign_in_of(&next, &id), first);
    // It is for this machine alone.
    let report = serde_json::to_string(&lab.service.report()).unwrap();
    assert!(!report.contains(&first));
    assert!(!lab.log.text().contains(&first));

    // The same person again.
    lab.sign_out(&id).await.unwrap();
    lab.until(&id, |report| report.state == SignInState::SignedOut)
        .await;
    let list = || fs::read_to_string(lab.codex.root().join("instances.json")).unwrap();
    eventually("the list", || (!list().contains("sign_in\"")).then_some(())).await;
    lab.start_sign_in(&id).await;
    lab.until(&id, |report| report.account.is_some()).await;
    assert_ne!(sign_in_of(&lab.service, &id), first);
    lab.finish().await;
}

#[tokio::test]
async fn a_login_made_without_apas_has_a_sign_in_of_its_own_too() {
    let lab = Lab::new("ok");
    let id = lab.add().await;
    let signed_in = || async {
        fs::write(lab.auth_file(&id), "{}").unwrap();
        lab.until(&id, |report| report.state == SignInState::SignedIn)
            .await;
        // The first tab may start before the list has it.
        sign_in_of(&lab.service, &id)
    };
    let list = lab.codex.root().join("instances.json");
    let stored = |sign_in: &str| fs::read_to_string(&list).unwrap().contains(sign_in);

    let first = signed_in().await;
    eventually("it to be stored", || stored(&first).then_some(())).await;
    let next = lab.codex.service_with(timings(), "http://127.0.0.1:9/");
    assert_eq!(sign_in_of(&next, &id), first);
    next.stop().await;
    lab.until(&id, |report| report.account.is_some()).await;
    // Somebody else's.
    a_late_codex_stores(&lab.codex, &id, OTHER_EMAIL).unwrap();
    lab.until(&id, |report| {
        let account = report.account.as_ref();
        account.is_some_and(|account| account.email.as_deref() == Some(OTHER_EMAIL))
    })
    .await;
    assert_ne!(sign_in_of(&lab.service, &id), first);
    lab.finish().await;
}

#[tokio::test]
async fn a_sign_in_that_cannot_be_stored_matches_nothing_later() {
    let lab = Lab::new("ok");
    let id = lab.add().await;
    // Nothing can be written beside the list any more.
    let root = lab.codex.root();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o500)).unwrap();
    fs::write(lab.auth_file(&id), "{}").unwrap();
    lab.until(&id, |report| report.state == SignInState::SignedIn)
        .await;
    let first = sign_in_of(&lab.service, &id);
    some_checks().await;
    assert_eq!(sign_in_of(&lab.service, &id), first);
    lab.service.stop().await;
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let next = lab.codex.service_with(timings(), "http://127.0.0.1:9/");
    assert_ne!(sign_in_of(&next, &id), first);
    next.stop().await;
    lab.finish().await;
}

#[tokio::test]
async fn limits_are_refreshed_only_for_an_instance_with_a_tab() {
    let (url, requests) = usage_server().await;
    let lab = Lab::with("ok", timings(), &url);
    let id = lab.add_signed_in().await;
    lab.until(&id, |report| report.limits.is_some()).await;
    // Let them look old, as after fifteen minutes.
    let cache = lab.codex.root().join(&id).join("usage.json");
    eventually("the cache", || cache.exists().then_some(())).await;
    assert_eq!(mode_of(&cache), 0o600);
    lab.service.stop().await;
    let mut old: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&cache).unwrap()).unwrap();
    old["fetched_at"] = "2026-01-01T00:00:00Z".into();
    fs::write(&cache, old.to_string()).unwrap();

    let next = lab.codex.service_with(timings(), &url);
    next.refresh_limits();
    some_checks().await;
    assert_eq!(requests.lock().unwrap().len(), 1, "no tab, no request");
    let (_, _lease) = next.begin_launch(&id, Uuid::new_v4(), 1).unwrap();
    next.refresh_limits();
    eventually("a request", || {
        let limits = next.report().instances.remove(0).limits.unwrap();
        (limits.fetched_at.as_deref() != Some("2026-01-01T00:00:00Z")).then_some(())
    })
    .await;
    // Recent ones are kept: the daemon also asks after each reconnect.
    next.refresh_limits();
    some_checks().await;
    assert_eq!(requests.lock().unwrap().len(), 2);
    next.stop().await;
    lab.finish().await;
}

// ---- Nothing is left behind -------------------------------------------------

#[tokio::test]
async fn a_codex_that_does_not_end_is_ended() {
    let short = Timings {
        close: Duration::from_millis(200),
        ..timings()
    };
    let lab = Lab::with("stubborn", short, "http://127.0.0.1:9/");
    let id = lab.add_signed_in().await;
    lab.until_sign_in_ended(&id).await;
    lab.codex.assert_nothing_runs().await;
    lab.finish().await;
}

#[tokio::test]
async fn a_stopping_daemon_ends_the_sign_in_and_starts_nothing() {
    let short = Timings {
        close: Duration::from_millis(200),
        ..timings()
    };
    let lab = Lab::with("stubborn", short, "http://127.0.0.1:9/");
    let id = lab.add().await;
    lab.start_sign_in(&id).await;
    lab.until(&id, |report| {
        report
            .pending
            .as_ref()
            .is_some_and(|pending| pending.code.is_some())
    })
    .await;
    assert!(lab.service.has_processes());
    lab.service.stop().await;
    assert!(!lab.service.has_processes());
    lab.codex.assert_nothing_runs().await;
    let sign_in = Action::SignIn {
        instance_id: id,
        notice: 1,
    };
    assert_eq!(
        lab.ask(sign_in).await,
        Err("APAS on zoo-005 is stopping. Nothing was changed.".into())
    );
    lab.finish().await;
}

/// What runs just before an `exec`, which runs no destructor.
#[tokio::test]
async fn a_daemon_that_stops_ends_a_codex_that_does_not_answer() {
    let patient = Timings {
        answer: Duration::from_secs(3600),
        close: Duration::from_millis(200),
        ..timings()
    };
    let lab = Lab::with("ok", patient, "http://127.0.0.1:9/");
    let id = lab.add_signed_in().await;
    lab.codex.set_mode("silent");
    lab.sign_out(&id).await.unwrap();
    eventually("the log-out", || {
        let calls = lab.codex.calls();
        calls.contains(&"account/logout".into()).then_some(())
    })
    .await;
    assert!(lab.service.has_processes());
    // A log-out is not cancelled like a sign-in, but the daemon has to go.
    lab.service.stop().await;
    assert!(!lab.service.has_processes());
    lab.finish().await;
}

#[tokio::test]
async fn a_replaced_daemon_leaves_no_codex_to_nobody() {
    let lab = Lab::new("stubborn");
    let id = lab.add().await;
    lab.start_sign_in(&id).await;
    lab.until(&id, |report| {
        report
            .pending
            .as_ref()
            .is_some_and(|pending| pending.code.is_some())
    })
    .await;
    // No await in between: the runtime does not run again either.
    let ended = lab.service.end_processes();
    assert!(!lab.service.has_processes());
    lab.codex.assert_nothing_runs().await;
    lab.until_sign_in_ended(&id).await;
    // Another thread may ask for a sign-in before the `exec`. Its Codex would
    // be the one that is left behind.
    let calls = lab.codex.calls().len();
    lab.start_sign_in(&id).await;
    let report = lab.until_sign_in_ended(&id).await;
    assert_eq!(
        report.failure.unwrap().message,
        "Codex on zoo-005 ended before the sign-in was finished. Try again."
    );
    assert_eq!(lab.codex.calls().len(), calls, "nothing was started");
    // The `exec` failed, so the daemon goes on.
    drop(ended);
    lab.codex.set_mode("ok");
    lab.codex.approve();
    lab.start_sign_in(&id).await;
    lab.until(&id, |report| report.account.is_some()).await;
    lab.finish().await;
}

// ---- One connection ---------------------------------------------------------

fn negotiated() -> Vec<String> {
    vec![shared::CODEX_INSTANCES_CAPABILITY.to_string()]
}

async fn soon(link: &mut Link) -> Option<DaemonToServer> {
    tokio::time::timeout(Duration::from_millis(300), link.next())
        .await
        .ok()
}

fn names(message: Option<DaemonToServer>) -> Vec<String> {
    let Some(DaemonToServer::CodexInstances { report }) = message else {
        panic!("not a report");
    };
    let instances = report.instances.into_iter();
    instances.map(|instance| instance.name).collect()
}

#[tokio::test]
async fn a_server_is_told_after_each_registration_and_change() {
    let lab = Lab::new("ok");
    let id = lab.add().await;
    let mut link = Link::new(lab.service.clone());
    assert!(soon(&mut link).await.is_none(), "not registered yet");
    link.registered(&negotiated());
    assert_eq!(names(soon(&mut link).await), [NAME]);
    let first = Instant::now();
    some_checks().await;
    assert!(soon(&mut link).await.is_none(), "nothing changed");

    // Several changes in a moment are one report, a second after the last.
    for name in ["One", "Two"] {
        lab.ask(Action::Rename {
            instance_id: id.clone(),
            name: name.into(),
        })
        .await
        .unwrap();
        // Dropped while it waits: nothing may get lost.
        let _ = tokio::time::timeout(Duration::from_millis(20), link.next()).await;
    }
    assert_eq!(names(Some(link.next().await)), ["Two"]);
    assert!(first.elapsed() >= Duration::from_millis(950));
    assert!(soon(&mut link).await.is_none());

    link.registered(&negotiated());
    assert_eq!(names(Some(link.next().await)), ["Two"]);
    // The server was replaced by an older one, which could not read it.
    link.registered(&[]);
    link.command(CodexInstanceCommand {
        request_id: "ignored".into(),
        requested_by: None,
        action: delete(&id),
    });
    assert!(soon(&mut link).await.is_none());
    assert_eq!(lab.service.report().instances.len(), 1);
    lab.finish().await;
}

#[tokio::test]
async fn an_unchanged_report_is_repeated_so_that_the_server_can_ask_again() {
    let lab = Lab::new("ok");
    lab.add().await;
    let mut link = Link::new(lab.service.clone());
    link.repeated_after = Duration::from_millis(1500);
    assert!(link.report().is_none(), "not registered yet");
    link.registered(&negotiated());
    let told = Instant::now();
    assert_eq!(names(link.report()), [NAME]);
    assert!(link.report().is_none(), "it was told that");
    for times in 1..=2 {
        assert_eq!(names(Some(link.next().await)), [NAME]);
        assert!(told.elapsed() >= Duration::from_millis(1500) * times);
    }
    lab.finish().await;
}

/// Ask as the server does. The answer, and what this machine had reported when
/// it came.
async fn change(
    lab: &Lab,
    link: &mut Link,
    action: Action,
    finished: impl Fn(&[CodexInstanceReport]) -> bool,
) -> (bool, Vec<CodexInstanceReport>) {
    let asked = Uuid::new_v4().to_string();
    link.command(CodexInstanceCommand {
        request_id: asked.clone(),
        requested_by: Some(lab.person),
        action,
    });
    // The daemon's loop has other things to do, too.
    eventually("the change", || {
        finished(&lab.service.report().instances).then_some(())
    })
    .await;
    let mut reported = None;
    loop {
        let next = tokio::time::timeout(Duration::from_secs(30), link.next()).await;
        match next.expect("neither waits") {
            DaemonToServer::CodexInstances { report } => reported = Some(report.instances),
            DaemonToServer::CodexInstanceReceipt {
                request_id,
                accepted,
                ..
            } => {
                assert_eq!(request_id, asked);
                return (accepted, reported.unwrap_or_default());
            }
            _ => panic!("neither a report nor an answer"),
        }
    }
}

/// The server decides the next change by the last report.
#[tokio::test]
async fn an_accepted_change_is_reported_before_it_is_answered() {
    let lab = Lab::new("ok");
    let mut link = Link::new(lab.service.clone());
    // One that waited for its time would never come.
    link.between_reports = Duration::from_secs(3600);
    link.registered(&negotiated());
    assert!(names(link.report()).is_empty());

    let add = |name: &str| Action::Add { name: name.into() };
    let (accepted, reported) = change(&lab, &mut link, add("One"), |now| now.len() == 1).await;
    assert!(accepted);
    let id = reported[0].instance_id.clone();
    let (accepted, reported) = change(&lab, &mut link, add("Two"), |now| now.len() == 2).await;
    assert!(accepted);
    assert_eq!(reported.len(), 2);
    let other = reported
        .into_iter()
        .find(|instance| instance.instance_id != id);
    let other = other.unwrap().instance_id;

    let rename = Action::Rename {
        instance_id: id.clone(),
        name: "Three".into(),
    };
    let named = |now: &[CodexInstanceReport]| now.iter().any(|one| one.name == "Three");
    let (accepted, reported) = change(&lab, &mut link, rename, named).await;
    assert!(accepted && named(&reported));

    let sign_in = Action::SignIn {
        instance_id: id.clone(),
        notice: 1,
    };
    let pending = |now: &[CodexInstanceReport]| now.iter().any(|one| one.pending.is_some());
    let (accepted, reported) = change(&lab, &mut link, sign_in, pending).await;
    assert!(accepted && pending(&reported));

    // It changed nothing, so there is nothing to say before.
    let (accepted, reported) = change(&lab, &mut link, add("Two"), |_| true).await;
    assert!(!accepted);
    assert!(reported.is_empty() || pending(&reported));

    lab.codex.approve();
    lab.until(&id, |report| report.account.is_some()).await;
    lab.until_sign_in_ended(&id).await;
    let signed_out = |now: &[CodexInstanceReport]| {
        now.iter()
            .all(|one| one.state == SignInState::SignedOut && one.pending.is_none())
    };
    let (accepted, reported) = change(&lab, &mut link, sign_out(&id), signed_out).await;
    assert!(accepted && signed_out(&reported));
    assert_eq!(reported.len(), 2);

    let one_left = |now: &[CodexInstanceReport]| now.len() == 1 && now[0].instance_id == other;
    let (accepted, reported) = change(&lab, &mut link, delete(&id), one_left).await;
    assert!(accepted && one_left(&reported));
    lab.finish().await;
}
