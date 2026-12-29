//! Decision 5: who may do what, for each kind of person, and the order in
//! which a request is checked.

use super::*;

const NOT_YOURS_TO_ADD: &str = "Only this machine's owner can add a Codex login.";
const NOT_YOURS_TO_MANAGE: &str = "Only this machine's owner can rename or delete a Codex login.";
const NOT_YOURS_TO_CANCEL: &str =
    "Only the person who started this sign-in, or this machine's owner, can cancel it.";
const NOT_YOURS_TO_SIGN_OUT: &str =
    "Only the person who signed in, or this machine's owner, can sign this Codex login out.";

const FREE: &str = "0000000000a0";
const MINE: &str = "0000000000a1";
const THEIRS: &str = "0000000000a2";
const NOBODYS: &str = "0000000000a3";
const I_AM_SIGNING_IN: &str = "0000000000a4";
const THEY_ARE_SIGNING_IN: &str = "0000000000a5";

/// One instance of every kind, as seen by `person`.
fn every_kind(person: Uuid, somebody_else: Uuid) -> Vec<CodexInstanceReport> {
    vec![
        signed_out(FREE),
        signed_in(MINE, Some(person)),
        signed_in(THEIRS, Some(somebody_else)),
        signed_in(NOBODYS, None),
        signing_in(I_AM_SIGNING_IN, person, LINK),
        signing_in(THEY_ARE_SIGNING_IN, somebody_else, LINK),
    ]
}

/// Every action on every kind of instance.
fn every_request() -> Vec<CodexInstanceAction> {
    let mut requests = vec![add("New one")];
    for id in [
        FREE,
        MINE,
        THEIRS,
        NOBODYS,
        I_AM_SIGNING_IN,
        THEY_ARE_SIGNING_IN,
    ] {
        requests.extend([
            sign_in(id),
            cancel(id),
            sign_out(id),
            rename(id, "Other name"),
            delete(id),
        ]);
    }
    requests
}

/// The table of Decision 5 for a person who reaches the machine as `access`:
/// `None` where the request is forwarded, else the exact refusal.
fn expected(access: CodexAccess, action: &CodexInstanceAction) -> Option<&'static str> {
    let owner = match access {
        CodexAccess::None => return Some("You cannot use Codex instances on this machine."),
        CodexAccess::User => false,
        CodexAccess::MachineOwner => true,
    };
    match action {
        CodexInstanceAction::Add { .. } => (!owner).then_some(NOT_YOURS_TO_ADD),
        CodexInstanceAction::Rename { .. } | CodexInstanceAction::Delete { .. } => {
            (!owner).then_some(NOT_YOURS_TO_MANAGE)
        }
        CodexInstanceAction::SignIn { instance_id, .. } => match instance_id.as_str() {
            FREE => None,
            MINE | THEIRS | NOBODYS => {
                Some("This Codex login is already signed in. Sign it out first.")
            }
            _ => Some("A sign-in to this Codex login is already under way."),
        },
        CodexInstanceAction::CancelSignIn { instance_id } => match instance_id.as_str() {
            I_AM_SIGNING_IN => None,
            THEY_ARE_SIGNING_IN => (!owner).then_some(NOT_YOURS_TO_CANCEL),
            _ => Some("No sign-in to this Codex login is under way."),
        },
        CodexInstanceAction::SignOut { instance_id } => match instance_id.as_str() {
            MINE => None,
            THEIRS | NOBODYS => (!owner).then_some(NOT_YOURS_TO_SIGN_OUT),
            _ => Some("This Codex login is already signed out."),
        },
    }
}

/// The flag a view carries for `action`.
fn flag(view: &CodexInstancesView, action: &CodexInstanceAction) -> bool {
    match action {
        CodexInstanceAction::Add { .. } => view.can_add,
        CodexInstanceAction::Rename { instance_id, .. } => instance(view, instance_id).can_rename,
        CodexInstanceAction::Delete { instance_id } => instance(view, instance_id).can_delete,
        CodexInstanceAction::SignIn { instance_id, .. } => instance(view, instance_id).can_sign_in,
        CodexInstanceAction::CancelSignIn { instance_id } => instance(view, instance_id).can_cancel,
        CodexInstanceAction::SignOut { instance_id } => instance(view, instance_id).can_sign_out,
    }
}

struct Case {
    who: &'static str,
    person: Uuid,
    /// The session the page is on, which its requests name.
    session: Option<Uuid>,
    /// The machine asked about, and its daemon's.
    machine: Uuid,
    access: CodexAccess,
}

/// Every cell of the table, over the sockets: what is allowed reaches the
/// machine under the person's own account and is answered by it, what is
/// refused never reaches it, and the flags the person was sent say the same.
#[tokio::test]
async fn every_cell_of_the_permission_table_for_every_kind_of_person() {
    let w = world().await;
    let mut here = w.daemon_here().await;
    let mut elsewhere = w.daemon_elsewhere().await;

    let somebody_else = w.person("somebody-else").await;
    let member = w.person("member").await;
    let member_elsewhere = w.person("member-elsewhere").await;
    let project_member = w.person("project-member").await;
    let stranger = w.person("stranger").await;
    // `somebody_else` keeps access, or the server would end their login.
    w.join_cluster("somebody-else", &[w.here, w.elsewhere])
        .await;
    w.join_cluster("member", &[w.here]).await;
    w.join_cluster("member-elsewhere", &[w.elsewhere]).await;
    w.share_project(w.project, project_member).await;
    // Somebody else's project that the owner's machine hosts. Its members
    // read it, and need the cluster too before they may use the machine.
    let hosted_owner = w.person("hosted-owner").await;
    let hosted_member = w.person("hosted-member").await;
    let hosted = w.project_of(hosted_owner, w.owner).await;
    w.state
        .db
        .add_project_member(
            &hosted_owner.to_string(),
            &hosted.to_string(),
            &hosted_member.to_string(),
        )
        .await
        .unwrap();
    here.send(&DaemonToServer::Heartbeat {
        projects: vec![listed(&w.project), listed(&hosted)],
    })
    .await;

    let session = Some(w.project);
    let case = |who, person, session, machine, access| Case {
        who,
        person,
        session,
        machine,
        access,
    };
    use CodexAccess::{MachineOwner, None as NoAccess, User};
    for case in [
        case("the machine's owner", w.owner, None, w.here, MachineOwner),
        case("a member with the machine", member, None, w.here, User),
        case(
            "a member without the machine",
            member_elsewhere,
            None,
            w.here,
            NoAccess,
        ),
        case(
            "a member without the machine, naming the project",
            member_elsewhere,
            session,
            w.here,
            NoAccess,
        ),
        case(
            "a project member, from the project",
            project_member,
            session,
            w.here,
            User,
        ),
        case(
            "a project member, not from the project",
            project_member,
            None,
            w.here,
            NoAccess,
        ),
        case(
            "a project member, about the owner's other machine",
            project_member,
            session,
            w.elsewhere,
            NoAccess,
        ),
        case(
            "a member of a project the machine only hosts",
            hosted_member,
            Some(hosted),
            w.here,
            NoAccess,
        ),
        case("a stranger", stranger, None, w.here, NoAccess),
        case(
            "a stranger, naming the project",
            stranger,
            session,
            w.here,
            NoAccess,
        ),
    ] {
        let who = case.who;
        let (daemon, host) = if case.machine == w.here {
            (&mut here, HERE)
        } else {
            (&mut elsewhere, ELSEWHERE)
        };
        for (person, id) in [
            (case.person, MINE),
            (somebody_else, THEIRS),
            (case.person, I_AM_SIGNING_IN),
            (somebody_else, THEY_ARE_SIGNING_IN),
        ] {
            w.start_sign_in(daemon, case.machine, person, id).await;
        }
        daemon.report(every_kind(case.person, somebody_else)).await;
        w.handled(daemon, case.machine, host).await;
        // The logins of a person without access are ended; that is
        // `access_ends.rs`.
        w.commands(daemon, case.machine).await;

        let (mut viewer, mut frames) = w.viewer(case.person).await;
        if let Some(session) = case.session {
            frames.extend(viewer.attach(session).await);
        }
        let view = views(&frames, case.machine).pop();
        if case.access == NoAccess {
            assert_eq!(view, None, "{who} is shown nothing");
            assert!(
                !viewer.raw.contains(NAME) || case.machine == w.elsewhere,
                "{who}: a name went out"
            );
        } else {
            assert!(view.is_some(), "{who} is shown the machine");
        }

        for (index, action) in every_request().into_iter().enumerate() {
            let request = format!("request-{index}");
            viewer
                .ask(case.machine, case.session, &request, action.clone())
                .await;
            let expected = expected(case.access, &action);
            if let Some(view) = &view {
                assert_eq!(
                    flag(view, &action),
                    expected.is_none(),
                    "{who}: the flag for {action:?}"
                );
            }
            match expected {
                None => {
                    let command = daemon.command().await;
                    assert_eq!(command.action, action, "{who}");
                    assert_eq!(command.requested_by, Some(case.person), "{who}");
                    let answer = Receipt {
                        accepted: true,
                        reason: None,
                        instance_id: matches!(action, CodexInstanceAction::Add { .. })
                            .then(|| "00000000beef".to_string()),
                    };
                    daemon.answer(&command.request_id, answer.clone()).await;
                    assert_eq!(viewer.receipt(&request).await, answer, "{who}: {action:?}");
                }
                Some(reason) => assert_eq!(
                    viewer.receipt(&request).await,
                    refused(reason),
                    "{who}: {action:?}"
                ),
            }
        }
        assert_eq!(
            w.commands(daemon, case.machine).await,
            vec![],
            "{who}: a refused request reached the machine"
        );
    }
}

/// The hole the runtime check alone would leave: a project role is enough for
/// it on every machine of the project's owner. The project member learns
/// nothing about the owner's other machine, whether or not it exists.
#[tokio::test]
async fn a_project_member_learns_nothing_about_another_machine_of_the_same_owner() {
    let w = world().await;
    let project_member = w.person("project-member").await;
    w.share_project(w.project, project_member).await;
    let mut here = w.daemon_here().await;
    let mut elsewhere = w.daemon_elsewhere().await;
    let secret = CodexInstanceReport {
        name: "Only on the other machine".to_string(),
        ..signed_in(THEIRS, Some(w.owner))
    };
    here.report(vec![signed_out(FREE)]).await;
    elsewhere.report(vec![secret.clone()]).await;
    w.handled(&mut here, w.here, HERE).await;
    w.handled(&mut elsewhere, w.elsewhere, ELSEWHERE).await;
    assert!(
        w.state
            .db
            .check_session_runtime_access(
                &w.project.to_string(),
                &project_member.to_string(),
                Some(&w.elsewhere.to_string()),
            )
            .await
            .unwrap(),
        "the runtime check does not tell the machines apart"
    );

    let (mut viewer, _) = w.viewer(project_member).await;
    let frames = viewer.attach(w.project).await;
    assert_eq!(views(&frames, w.here).len(), 1);
    assert_eq!(views(&frames, w.elsewhere), vec![]);
    // Nor when it changes while they look.
    elsewhere.report(vec![secret]).await;
    w.handled(&mut elsewhere, w.elsewhere, ELSEWHERE).await;
    // A machine that exists and one that does not get the same answer.
    for (request, machine) in [("other", w.elsewhere), ("none", Uuid::new_v4())] {
        viewer
            .ask(machine, Some(w.project), request, sign_in(THEIRS))
            .await;
        assert_eq!(
            viewer.receipt(request).await,
            refused("You cannot use Codex instances on this machine.")
        );
    }
    viewer.so_far().await;
    for value in ["Only on the other machine", CHATGPT_EMAIL, THEIRS] {
        assert!(!viewer.raw.contains(value), "{value} went out");
    }
}

/// The same project can also be checked out on a machine of another account.
/// A role in it, or its ownership, gives nothing there: the session runs under
/// a different account than the machine.
#[tokio::test]
async fn a_shared_project_does_not_open_another_accounts_machine() {
    let w = world().await;
    let project_owner = w.person("project-owner").await;
    let member = w.person("member").await;
    let project = w.project_of(project_owner, project_owner).await;
    w.state
        .db
        .add_project_member(
            &project_owner.to_string(),
            &project.to_string(),
            &member.to_string(),
        )
        .await
        .unwrap();
    let (mut daemon, _) = w
        .daemon_as(w.owner, w.here, HERE, &[w.project, project], DAEMON)
        .await;
    daemon.report(vec![signed_in(THEIRS, Some(w.owner))]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    for person in [project_owner, member] {
        let (mut viewer, _) = w.viewer(person).await;
        let frames = viewer.attach(project).await;
        assert_eq!(views(&frames, w.here), vec![]);
        viewer
            .ask(w.here, Some(project), "theirs", sign_in(THEIRS))
            .await;
        assert_eq!(
            viewer.receipt("theirs").await,
            refused("You cannot use Codex instances on this machine.")
        );
        for value in [NAME, CHATGPT_EMAIL] {
            assert!(!viewer.raw.contains(value), "{value} went out");
        }
    }
}

/// Access, support, online, the action's own rule, the notice, the name: a
/// request that fails several is told the first.
#[tokio::test]
async fn a_request_is_checked_in_the_documented_order() {
    let w = world().await;
    let stranger = w.person("stranger").await;
    let (mut owner, _) = w.viewer(w.owner).await;
    let (mut outsider, _) = w.viewer(stranger).await;
    let wrong_notice = CodexInstanceAction::SignIn {
        instance_id: FREE.to_string(),
        notice: CODEX_SIGN_IN_NOTICE_VERSION + 1,
    };
    let no_access = refused("You cannot use Codex instances on this machine.");

    // An older daemon, first online and then away.
    let older =
        refused("zoo-005 runs an older APAS without Codex instances. Reboot zoo-005 to update it.");
    let (mut daemon, _) = w
        .daemon_as(w.owner, w.here, HERE, &[w.project], OLDER_DAEMON)
        .await;
    owner.ask(w.here, None, "older", wrong_notice.clone()).await;
    assert_eq!(owner.receipt("older").await, older);
    outsider
        .ask(w.here, None, "older", wrong_notice.clone())
        .await;
    assert_eq!(outsider.receipt("older").await, no_access);
    assert_eq!(w.commands(&mut daemon, w.here).await, vec![]);
    w.disconnect(daemon, w.here).await;
    owner
        .ask(w.here, None, "older-away", wrong_notice.clone())
        .await;
    assert_eq!(owner.receipt("older-away").await, older);

    // A capable one that has not reported.
    let mut daemon = w.daemon_here().await;
    owner.ask(w.here, None, "unknown", add("Fine")).await;
    assert_eq!(
        owner.receipt("unknown").await,
        refused("zoo-005 has not reported its Codex instances yet. Try again in a moment.")
    );
    daemon
        .report(vec![signed_out(FREE), signed_in(MINE, Some(w.owner))])
        .await;
    w.handled(&mut daemon, w.here, HERE).await;

    // The action's own rule before the notice and before the name.
    owner
        .ask(
            w.here,
            None,
            "rule-first",
            CodexInstanceAction::SignIn {
                instance_id: MINE.to_string(),
                notice: CODEX_SIGN_IN_NOTICE_VERSION + 1,
            },
        )
        .await;
    assert_eq!(
        owner.receipt("rule-first").await,
        refused("This Codex login is already signed in. Sign it out first.")
    );
    for (request, action, reason) in [
        (
            "gone",
            rename("0000000000ff", ""),
            "This Codex login no longer exists on this machine.",
        ),
        (
            "not-an-id",
            delete("../../etc"),
            "This Codex login no longer exists on this machine.",
        ),
    ] {
        owner.ask(w.here, None, request, action).await;
        assert_eq!(owner.receipt(request).await, refused(reason));
    }

    // Any other version of the notice than the current one.
    for (index, notice) in [0, CODEX_SIGN_IN_NOTICE_VERSION + 1]
        .into_iter()
        .enumerate()
    {
        let request = format!("notice-{index}");
        owner
            .ask(
                w.here,
                None,
                &request,
                CodexInstanceAction::SignIn {
                    instance_id: FREE.to_string(),
                    notice,
                },
            )
            .await;
        assert_eq!(
            owner.receipt(&request).await,
            refused("Reload the page to read the current sign-in notice.")
        );
    }

    // The names, with the contract's own texts.
    for (index, name) in ["", "   ", "dEfAuLt", "line\nbreak", &"x".repeat(41)]
        .into_iter()
        .enumerate()
    {
        let reason = normalize_codex_instance_name(name).unwrap_err();
        for (kind, action) in [("add", add(name)), ("rename", rename(FREE, name))] {
            let request = format!("name-{kind}-{index}");
            owner.ask(w.here, None, &request, action).await;
            assert_eq!(owner.receipt(&request).await, refused(reason.clone()));
        }
    }
    assert_eq!(
        w.commands(&mut daemon, w.here).await,
        vec![],
        "nothing refused reached the machine"
    );

    // An accepted name goes out trimmed.
    owner.ask(w.here, None, "trimmed", add("  Mine  ")).await;
    let command = daemon.command().await;
    assert_eq!(command.action, add("Mine"));
    daemon.accept(&command).await;
    owner.receipt("trimmed").await;

    // Away.
    w.disconnect(daemon, w.here).await;
    let offline = refused("zoo-005 is offline. Nothing was changed.");
    for (index, action) in every_request().into_iter().enumerate() {
        let request = format!("offline-{index}");
        owner.ask(w.here, None, &request, action).await;
        assert_eq!(owner.receipt(&request).await, offline);
    }
    outsider.ask(w.here, None, "offline", add("Mine")).await;
    assert_eq!(outsider.receipt("offline").await, no_access);
}

/// What the machine itself rules out for everyone, its owner included.
#[tokio::test]
async fn a_full_or_unavailable_machine_takes_no_new_login() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    let (mut owner, _) = w.viewer(w.owner).await;
    let full = (0..CODEX_INSTANCES_MAX)
        .map(|index| signed_out(&format!("{index:012x}")))
        .collect();
    daemon.report(full).await;
    let view = owner.view(w.here, "the full list", |_| true).await;
    assert!(!view.can_add);
    owner.ask(w.here, None, "full", add("One more")).await;
    assert_eq!(
        owner.receipt("full").await,
        refused("This machine has 20 Codex logins, the most it can keep. Delete one first.")
    );

    let reason = "zoo-005 has no private local storage for Codex instances.";
    daemon
        .send(&DaemonToServer::CodexInstances {
            report: Box::new(CodexMachineReport {
                unavailable_reason: Some(reason.to_string()),
                instances: vec![signed_out(FREE)],
            }),
        })
        .await;
    let view = owner
        .view(w.here, "the reason", |view| {
            view.unavailable_reason.is_some()
        })
        .await;
    assert_eq!(view.unavailable_reason.as_deref(), Some(reason));
    assert!(!view.can_add && !view.instances[0].can_sign_in);
    for (request, action) in [("add", add("One")), ("sign-in", sign_in(FREE))] {
        owner.ask(w.here, None, request, action).await;
        assert_eq!(owner.receipt(request).await, refused(reason));
    }
    // One whose state cannot be read is not signed in to again.
    daemon
        .report(vec![CodexInstanceReport {
            state: CodexSignInState::Unknown,
            ..signed_out(FREE)
        }])
        .await;
    let view = owner
        .view(w.here, "the unknown state", |view| {
            view.unavailable_reason.is_none()
        })
        .await;
    assert!(!view.instances[0].can_sign_in);
    owner.ask(w.here, None, "unknown", sign_in(FREE)).await;
    assert_eq!(
        owner.receipt("unknown").await,
        refused("This Codex login cannot be signed in to now.")
    );
    assert_eq!(w.commands(&mut daemon, w.here).await, vec![]);
}

/// Request ids are chosen by viewers, and a daemon answers a repeated id with
/// its first answer. Two people who choose the same one get their own.
#[tokio::test]
async fn two_people_with_the_same_request_id_each_get_their_own_answer() {
    let w = world().await;
    let member = w.person("member").await;
    let mut daemon = w.daemon_here().await;
    let mut elsewhere = w.daemon_elsewhere().await;
    w.join_cluster("member", &[w.here]).await;
    daemon.report(vec![signed_out(FREE)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    let (mut second, _) = w.viewer(w.owner).await;
    let (mut other, _) = w.viewer(member).await;

    owner.ask(w.here, None, "1", add("New")).await;
    let owners = daemon.command().await;
    other.ask(w.here, None, "1", sign_in(FREE)).await;
    let members = daemon.command().await;
    // The same person in another browser tab.
    second.ask(w.here, None, "1", rename(FREE, "Else")).await;
    let seconds = daemon.command().await;
    let ids: HashSet<&str> = [&owners, &members, &seconds]
        .map(|command| command.request_id.as_str())
        .into();
    assert_eq!(ids.len(), 3);
    assert!(!ids.contains("1"), "a viewer's id never reaches the daemon");
    assert_eq!(owners.requested_by, Some(w.owner));
    assert_eq!(members.requested_by, Some(member));

    // Another machine cannot answer for this one.
    elsewhere
        .answer(&members.request_id, refused("not from this machine"))
        .await;
    w.handled(&mut elsewhere, w.elsewhere, ELSEWHERE).await;
    // Answered in another order than asked.
    daemon
        .answer(&members.request_id, refused("for the member"))
        .await;
    daemon
        .answer(
            &owners.request_id,
            Receipt {
                accepted: true,
                reason: None,
                instance_id: Some("00000000beef".to_string()),
            },
        )
        .await;
    daemon
        .answer(&seconds.request_id, refused("for the second tab"))
        .await;
    // A second answer to the same command is nobody's.
    daemon.answer(&members.request_id, refused("again")).await;
    w.handled(&mut daemon, w.here, HERE).await;

    let receipts = |frames: Vec<ServerToWeb>| -> Vec<(String, bool, Option<String>)> {
        frames
            .into_iter()
            .filter_map(|frame| match frame {
                ServerToWeb::CodexInstanceReceipt {
                    request_id,
                    accepted,
                    reason,
                    ..
                } => Some((request_id, accepted, reason)),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        receipts(other.so_far().await),
        vec![("1".into(), false, Some("for the member".into()))]
    );
    assert_eq!(
        receipts(owner.so_far().await),
        vec![("1".into(), true, None)]
    );
    assert_eq!(
        receipts(second.so_far().await),
        vec![("1".into(), false, Some("for the second tab".into()))]
    );

    // The same frame twice on one connection is one request.
    owner.ask(w.here, None, "2", add("Once")).await;
    owner.ask(w.here, None, "2", add("Once")).await;
    daemon.command().await;
    owner.so_far().await;
    assert_eq!(w.commands(&mut daemon, w.here).await, vec![]);
}

/// A daemon that goes away answers nothing, so the server does, at once and
/// once. A daemon that stays and is silent is given the limit.
#[tokio::test]
async fn a_change_that_is_not_confirmed_is_answered_once_and_never_repeated() {
    let w = world().await;
    let unconfirmed =
        refused("zoo-005 did not confirm the change. Check the list before trying again.");
    let mut daemon = w.daemon_here().await;
    daemon.report(vec![signed_out(FREE)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    assert_eq!(RECEIPT_WAIT, Duration::from_secs(20));

    owner.ask(w.here, None, "lost", add("New")).await;
    let lost = daemon.command().await;
    w.disconnect(daemon, w.here).await;
    assert_eq!(owner.receipt("lost").await, unconfirmed);

    // A replaced connection does not answer either, and the new one is not
    // sent the request again.
    let mut daemon = w.daemon_here().await;
    daemon.report(vec![signed_out(FREE)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    assert_eq!(w.commands(&mut daemon, w.here).await, vec![]);
    daemon.accept(&lost).await;
    owner.ask(w.here, None, "replaced", add("New")).await;
    daemon.command().await;
    let mut daemon = w.daemon_here().await;
    assert_eq!(owner.receipt("replaced").await, unconfirmed);
    daemon.report(vec![signed_out(FREE)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    assert_eq!(w.commands(&mut daemon, w.here).await, vec![]);

    // The limit, shortened. An answer after it changes nothing for the person
    // and is still recorded: the machine did it.
    let connection = w.connections(w.owner)[0];
    change_requested(
        &w.state,
        connection,
        WebToServer::ChangeCodexInstance {
            machine_id: w.here,
            session_id: None,
            request_id: "slow".to_string(),
            action: rename(FREE, "Slow"),
        },
        Duration::from_millis(50),
    )
    .await;
    let slow = daemon.command().await;
    assert_eq!(owner.receipt("slow").await, unconfirmed);
    assert_eq!(w.audit_rows().await, vec![]);
    daemon.accept(&slow).await;
    w.handled(&mut daemon, w.here, HERE).await;
    assert!(!owner
        .so_far()
        .await
        .iter()
        .any(|frame| matches!(frame, ServerToWeb::CodexInstanceReceipt { .. })));
    assert_eq!(w.audit_rows().await.len(), 1);
}

/// A request from a client that did not ask for Codex instances, or without a
/// usable id, does nothing and is answered with an ordinary error.
#[tokio::test]
async fn a_malformed_request_or_one_from_an_older_client_does_nothing() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    daemon.report(vec![signed_out(FREE)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let (mut older, _, _) = w.viewer_with(w.owner, OLDER_WEB).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    older.ask(w.here, None, "1", add("New")).await;
    owner.ask(w.here, None, "", add("New")).await;
    owner.ask(w.here, None, &"x".repeat(4096), add("New")).await;
    for (viewer, errors) in [(&mut older, 1), (&mut owner, 2)] {
        let frames = viewer.so_far().await;
        assert_eq!(
            frames
                .iter()
                .filter(|frame| matches!(frame, ServerToWeb::Error { .. }))
                .count(),
            errors
        );
        assert!(!frames
            .iter()
            .any(|frame| matches!(frame, ServerToWeb::CodexInstanceReceipt { .. })));
    }
    assert_eq!(w.commands(&mut daemon, w.here).await, vec![]);
}

/// Its connections are closed as well. This is for a request or a view that
/// was already under way.
#[tokio::test]
async fn a_suspended_account_has_no_access_by_any_way() {
    let w = world().await;
    let member = w.person("member").await;
    let project_member = w.person("project-member").await;
    w.share_project(w.project, project_member).await;
    let _daemon = w.daemon_here().await;
    w.join_cluster("member", &[w.here]).await;
    let session = Some(w.project);
    for (person, before) in [
        (member, CodexAccess::User),
        (project_member, CodexAccess::User),
        (w.owner, CodexAccess::MachineOwner),
    ] {
        assert_eq!(
            codex_access(&w.state, person, w.here, session).await,
            before
        );
        w.http(
            &w.admin_token().await,
            Method::PATCH,
            &format!("/admin/users/{person}"),
            serde_json::json!({ "account_status": "suspended" }),
        )
        .await;
        assert_eq!(
            codex_access(&w.state, person, w.here, session).await,
            CodexAccess::None
        );
    }
}

/// The one check that turns a database error into "no access".
#[tokio::test]
async fn a_database_error_gives_no_access() {
    let w = world().await;
    let member = w.person("member").await;
    let _daemon = w.daemon_here().await;
    w.join_cluster("member", &[w.here]).await;
    assert_eq!(
        codex_access(&w.state, member, w.here, None).await,
        CodexAccess::User
    );
    sqlx::query("ALTER TABLE cluster_memberships RENAME TO moved_away")
        .execute(&w.pool)
        .await
        .unwrap();
    assert_eq!(
        codex_access(&w.state, member, w.here, None).await,
        CodexAccess::None
    );
}
