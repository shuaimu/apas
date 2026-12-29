//! Decision 6: whom the server believes to be behind a sign-in. A daemon is
//! any account's program, and an account can add anyone to its cluster by
//! email, so what it says about people is not taken from it.

use super::*;

const FREE: &str = "0000000000c0";
const OTHER: &str = "0000000000c1";
const USED: &str = "0000000000c2";

fn failed(id: &str, person: Uuid, message: &str) -> CodexInstanceReport {
    CodexInstanceReport {
        failure: Some(CodexSignInFailure {
            requested_by: person,
            message: message.to_string(),
        }),
        ..signed_out(id)
    }
}

/// `viewer`'s last view of `machine`, after everything sent so far.
async fn last_view(viewer: &mut Viewer, machine: Uuid) -> CodexInstancesView {
    views(&viewer.so_far().await, machine)
        .pop()
        .expect("a view of the machine")
}

/// Whose sign-in is under way on `id`, and whether the viewer has its code.
fn under_way(view: &CodexInstancesView, id: &str) -> Option<(bool, bool)> {
    instance(view, id)
        .signing_in
        .as_ref()
        .map(|signing_in| (signing_in.mine, signing_in.code.is_some()))
}

/// The attack: somebody adds a person to their cluster by email, and their
/// daemon reports a sign-in "requested by" that person with a code for the
/// attacker's own Codex. Whoever typed it would give the attacker their login.
#[tokio::test]
async fn a_daemon_cannot_show_a_person_a_sign_in_they_did_not_start() {
    let w = world().await;
    let victim = w.person("victim").await;
    let mut daemon = w.daemon_here().await;
    w.join_cluster("victim", &[w.here]).await;
    let (mut viewer, _) = w.viewer(victim).await;

    // In its first report, in a later one, after the machine's owner asked for
    // a sign-in there, and while the person signs in to another instance.
    let others = |first: CodexInstanceReport| vec![first, signed_out(OTHER)];
    for round in ["first", "later", "the owner's", "beside their own"] {
        if round == "the owner's" {
            w.start_sign_in(&mut daemon, w.here, w.owner, FREE).await;
        }
        if round == "beside their own" {
            w.start_sign_in(&mut daemon, w.here, victim, OTHER).await;
        }
        daemon.report(others(signing_in(FREE, victim, LINK))).await;
        w.handled(&mut daemon, w.here, HERE).await;
        let view = last_view(&mut viewer, w.here).await;
        assert_eq!(under_way(&view, FREE), Some((false, false)), "{round}");
        assert!(!instance(&view, FREE).can_cancel, "{round}");
        let words = "Type WXYZ-12345 at the page to continue.";
        daemon.report(others(failed(FREE, victim, words))).await;
        w.handled(&mut daemon, w.here, HERE).await;
        let view = last_view(&mut viewer, w.here).await;
        assert_eq!(instance(&view, FREE).failure, None, "{round}");
        // The sign-in nobody asked for is cancelled.
        let commands = w.commands(&mut daemon, w.here).await;
        let [command] = &commands[..] else {
            panic!("{round}: expected one command, got {commands:?}");
        };
        assert_eq!(
            (command.requested_by, &command.action),
            (None, &cancel(FREE))
        );
    }
    assert!(!viewer.raw.contains(USER_CODE) && !viewer.raw.contains(LINK));

    // Their own is theirs until it ends, and only once.
    viewer.ask(w.here, None, "own", sign_in(FREE)).await;
    let command = daemon.command().await;
    daemon.accept(&command).await;
    daemon.report(vec![signing_in(FREE, victim, LINK)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let view = last_view(&mut viewer, w.here).await;
    assert_eq!(under_way(&view, FREE), Some((true, true)));
    daemon.report(vec![signed_out(FREE)]).await;
    daemon.report(vec![signing_in(FREE, victim, LINK)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let view = last_view(&mut viewer, w.here).await;
    assert_eq!(under_way(&view, FREE), Some((false, false)));
}

/// A request the daemon refused, and one that is older than any sign-in can
/// be, stand for nothing.
#[tokio::test]
async fn a_refused_or_old_request_makes_no_sign_in_somebodys() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    daemon.report(vec![signed_out(FREE)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    owner.ask(w.here, None, "refused", sign_in(FREE)).await;
    let command = daemon.command().await;
    daemon
        .answer(&command.request_id, refused("Not now."))
        .await;
    daemon.report(vec![signing_in(FREE, w.owner, LINK)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let view = last_view(&mut owner, w.here).await;
    assert_eq!(under_way(&view, FREE), Some((false, false)), "refused");
    assert_eq!(w.commands(&mut daemon, w.here).await.len(), 1);

    // A request of another kind is no sign-in either.
    daemon.report(vec![signed_in(FREE, None)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    for (request, action) in [("sign out", sign_out(FREE)), ("delete", delete(FREE))] {
        owner.ask(w.here, None, request, action).await;
        let command = daemon.command().await;
        daemon.accept(&command).await;
        daemon.report(vec![signing_in(FREE, w.owner, LINK)]).await;
        w.handled(&mut daemon, w.here, HERE).await;
        let view = last_view(&mut owner, w.here).await;
        assert_eq!(under_way(&view, FREE), Some((false, false)), "{request}");
        daemon.report(vec![signed_in(FREE, None)]).await;
        w.handled(&mut daemon, w.here, HERE).await;
        assert_eq!(w.commands(&mut daemon, w.here).await.len(), 1);
    }
    daemon.report(vec![signed_out(FREE)]).await;
    w.handled(&mut daemon, w.here, HERE).await;

    // Asked twice, from two browser tabs. The daemon starts the first.
    for request in ["one", "two"] {
        owner.ask(w.here, None, request, sign_in(FREE)).await;
    }
    let (one, two) = (daemon.command().await, daemon.command().await);
    daemon.accept(&one).await;
    daemon.answer(&two.request_id, refused("Under way.")).await;
    for (minutes, whose) in [(16, (true, true)), (4, (false, false))] {
        w.handled(&mut daemon, w.here, HERE).await;
        w.state
            .sessions
            .let_codex_time_pass(&w.here, Duration::from_secs(minutes * 60));
        daemon.report(vec![signing_in(FREE, w.owner, LINK)]).await;
        w.handled(&mut daemon, w.here, HERE).await;
        let view = last_view(&mut owner, w.here).await;
        assert_eq!(under_way(&view, FREE), Some(whose), "{minutes} minutes on");
    }
}

/// What a person asked of one account's daemon says nothing about another's,
/// which can register the same machine and invite the same person.
#[tokio::test]
async fn a_request_does_not_pass_to_another_account_with_the_machine() {
    let w = world().await;
    let attacker = w.person("attacker").await;
    let victim = w.person("victim").await;
    let mut daemon = w.daemon_here().await;
    w.join_cluster("victim", &[w.here]).await;
    w.start_sign_in(&mut daemon, w.here, victim, FREE).await;
    let (mut taken, _) = w.daemon_as(attacker, w.here, HERE, &[], DAEMON).await;
    w.http(
        &w.token(attacker),
        Method::POST,
        "/cluster/members",
        serde_json::json!({
            "email": "victim@apas.example",
            "allowed_machine_ids": [w.here],
        }),
    )
    .await;
    let (mut viewer, _) = w.viewer(victim).await;
    taken.report(vec![signing_in(FREE, victim, LINK)]).await;
    w.handled(&mut taken, w.here, HERE).await;
    let view = last_view(&mut viewer, w.here).await;
    assert_eq!(view.owner_email.as_deref(), Some("attacker@apas.example"));
    assert_eq!(under_way(&view, FREE), Some((false, false)));
    assert!(!viewer.raw.contains(USER_CODE));
}

/// A request that could not be sent was not passed on.
#[tokio::test]
async fn an_unsent_request_makes_no_sign_in_somebodys() {
    let sessions = crate::session::SessionManager::new();
    let (machine, person) = (Uuid::new_v4(), Uuid::new_v4());
    let (sender, mut full) = tokio::sync::mpsc::channel(1);
    let info = machine_info(machine, HERE);
    sessions.register_daemon(machine, person, sender.clone(), info, vec![]);
    sessions.set_daemon_capabilities(machine, owned(DAEMON));
    while full.try_recv().is_ok() {}
    sender.try_send(ServerToDaemon::Heartbeat).unwrap();
    let origin = CodexRequestOrigin::Person(CodexRequester {
        connection_id: Uuid::new_v4(),
        user_id: person,
        request_id: "1".to_string(),
    });
    let sent = sessions.send_codex_command(machine, person, origin, sign_in(FREE));
    assert_eq!(sent, None);
    let report = CodexMachineReport {
        unavailable_reason: None,
        instances: vec![signing_in(FREE, person, LINK)],
    };
    sessions.store_codex_report(machine, person, report, &Default::default());
    let report = sessions.codex_machine(&machine).unwrap().report.unwrap();
    let pending = report.instances[0].pending.as_ref().unwrap();
    assert!(pending.requested_by != person && pending.code.is_none());
}

/// The same trust would write sign-ins that never happened into the history,
/// and turn any account id into its email.
#[tokio::test]
async fn a_daemon_cannot_put_a_login_in_somebodys_name() {
    let w = world().await;
    let victim = w.person("victim").await;
    let stranger = w.person("stranger").await;
    let mut daemon = w.daemon_here().await;
    w.join_cluster("victim", &[w.here]).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    let (mut viewer, _) = w.viewer(victim).await;

    // In the first report only somebody with access can be meant.
    daemon
        .report(vec![signed_in(USED, Some(stranger)), signed_out(FREE)])
        .await;
    // Later, nobody whose sign-in did not go through here, however often it
    // is said to be new.
    for second in 0..3 {
        daemon
            .report(vec![CodexInstanceReport {
                signed_in_at: Some(format!("2026-12-28T17:00:0{second}Z")),
                ..signed_in(FREE, Some(victim))
            }])
            .await;
    }
    w.handled(&mut daemon, w.here, HERE).await;
    for frame in views(&owner.so_far().await, w.here) {
        for instance in frame.instances {
            assert_eq!(instance.signed_in_by_email, None);
            assert!(!instance.signed_in_by_me);
        }
    }
    let view = last_view(&mut viewer, w.here).await;
    assert!(!instance(&view, FREE).signed_in_by_me);
    assert!(!instance(&view, FREE).can_sign_out);
    assert!(!owner.raw.contains("stranger@apas.example"));

    // The machine is told to sign the stranger out. That names nobody either.
    let commands = w.commands(&mut daemon, w.here).await;
    let [command] = &commands[..] else {
        panic!("expected one command, got {commands:?}");
    };
    assert_eq!(command.action, sign_out(USED));
    daemon.accept(command).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let rows = w.audit_rows().await;
    let [(actor, action, _, _, details)] = &rows[..] else {
        panic!("expected one row, got {rows:?}");
    };
    assert_eq!(
        (actor, action.as_str()),
        (&w.owner.to_string(), "codex_instance_signed_out")
    );
    assert_eq!(
        *details,
        serde_json::json!({
            "machine_id": w.here,
            "instance_id": USED,
            "source": "access_ended",
        })
    );
}

/// A sign-in is recorded once, when it completes, whatever the reports after
/// it say. It is the person's from then on, also while the daemon cannot say
/// whose it is.
#[tokio::test]
async fn a_completed_sign_in_is_recorded_once_and_stays_the_persons() {
    let w = world().await;
    let member = w.person("member").await;
    let mut daemon = w.daemon_here().await;
    w.join_cluster("member", &[w.here]).await;
    let (mut viewer, _) = w.viewer(member).await;
    daemon
        .report(vec![signed_out(FREE), signed_out(USED)])
        .await;
    w.handled(&mut daemon, w.here, HERE).await;
    viewer.ask(w.here, None, "1", sign_in(FREE)).await;
    let command = daemon.command().await;
    daemon.accept(&command).await;
    let unknown = CodexInstanceReport {
        state: CodexSignInState::Unknown,
        ..signed_out(FREE)
    };
    let login = |second: u32| CodexInstanceReport {
        signed_in_at: Some(format!("2026-12-28T17:00:0{second}Z")),
        ..signed_in(FREE, Some(member))
    };
    // It can complete before any report showed it under way.
    for report in [
        login(0),
        login(1),
        unknown.clone(),
        login(2),
        unknown.clone(),
    ] {
        daemon.report(vec![report, signed_out(USED)]).await;
        w.handled(&mut daemon, w.here, HERE).await;
        let view = last_view(&mut viewer, w.here).await;
        let shown = instance(&view, FREE);
        assert!(shown.signed_in_by_me && shown.can_sign_out);
        assert_eq!(
            shown.signed_in_by_email.as_deref(),
            Some("member@apas.example")
        );
    }
    let recorded: Vec<_> = w
        .audit_rows()
        .await
        .into_iter()
        .map(|(actor, action, ..)| (actor, action))
        .collect();
    let row = |action: &str| (member.to_string(), format!("codex_instance_{action}"));
    assert_eq!(recorded, vec![row("sign_in_started"), row("signed_in")]);

    // A daemon that does not answer the request first adds no more rows.
    viewer.ask(w.here, None, "2", sign_in(USED)).await;
    daemon.command().await;
    for second in 3..6 {
        let used = CodexInstanceReport {
            instance_id: USED.to_string(),
            ..login(second)
        };
        daemon.report(vec![unknown.clone(), used]).await;
    }
    w.handled(&mut daemon, w.here, HERE).await;
    assert_eq!(w.audit_rows().await.len(), 3);
    daemon.report(vec![unknown]).await;
    w.handled(&mut daemon, w.here, HERE).await;

    // The state is unknown now, and names nobody. Their login still ends with
    // their access.
    w.http(
        &w.token(w.owner),
        Method::DELETE,
        &format!("/cluster/members/{member}"),
        serde_json::Value::Null,
    )
    .await;
    let commands = w.commands(&mut daemon, w.here).await;
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].action, sign_out(FREE));
}

/// A login that somebody else's follows, or that nobody of APAS made, is not
/// the person's any more.
#[tokio::test]
async fn a_replaced_login_is_not_the_persons_before() {
    let w = world().await;
    let member = w.person("member").await;
    let mut daemon = w.daemon_here().await;
    w.join_cluster("member", &[w.here]).await;
    let (mut viewer, _) = w.viewer(member).await;
    let email = Some("member@apas.example".to_string());
    for next in [
        signed_in(USED, None),
        signed_in(USED, Some(w.owner)),
        signed_out(USED),
    ] {
        w.start_sign_in(&mut daemon, w.here, member, USED).await;
        for (report, theirs) in [
            (signed_in(USED, Some(member)), true),
            (next, false),
            (
                CodexInstanceReport {
                    state: CodexSignInState::Unknown,
                    ..signed_out(USED)
                },
                false,
            ),
        ] {
            daemon.report(vec![report]).await;
            w.handled(&mut daemon, w.here, HERE).await;
            let view = last_view(&mut viewer, w.here).await;
            let shown = instance(&view, USED);
            assert_eq!(shown.signed_in_by_me, theirs);
            // Nor is the next one named: nobody saw that sign-in.
            assert_eq!(shown.signed_in_by_email, email.clone().filter(|_| theirs));
        }
    }
}

/// The server restarts while a person is at OpenAI's page. The sign-in cannot
/// be told from one that nobody asked for, so its code is not shown again; it
/// is cancelled, and the person starts another. Logins of before are theirs if
/// they still have access, and nothing is recorded again.
#[tokio::test]
async fn a_restart_during_a_sign_in_cancels_it_and_keeps_the_logins() {
    let mut w = world().await;
    let member = w.person("member").await;
    let gone = w.person("gone").await;
    let mut daemon = w.daemon_here().await;
    w.join_cluster("member", &[w.here]).await;
    w.join_cluster("gone", &[w.here]).await;
    w.start_sign_in(&mut daemon, w.here, member, FREE).await;
    let logins = [signed_in(USED, Some(member)), signed_in(OTHER, Some(gone))];
    let reported = |first: CodexInstanceReport| {
        let mut instances = vec![first];
        instances.extend(logins.clone());
        instances
    };
    daemon
        .report(reported(signing_in(FREE, member, LINK)))
        .await;
    w.handled(&mut daemon, w.here, HERE).await;
    let (viewer, frames) = w.viewer(member).await;
    let view = views(&frames, w.here).pop().unwrap();
    assert_eq!(under_way(&view, FREE), Some((true, true)));
    let before = w.audit_rows().await;

    w.restart().await;
    drop((daemon, viewer));
    // Meanwhile one of the two lost their access.
    w.state
        .db
        .revoke_cluster_membership(&w.owner.to_string(), &gone.to_string())
        .await
        .unwrap();
    let (mut viewer, _) = w.viewer(member).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    let mut daemon = w.daemon_here().await;
    daemon
        .report(reported(signing_in(FREE, member, LINK)))
        .await;
    w.handled(&mut daemon, w.here, HERE).await;
    let view = last_view(&mut viewer, w.here).await;
    assert_eq!(under_way(&view, FREE), Some((false, false)));
    assert!(!viewer.raw.contains(USER_CODE));
    assert!(instance(&view, USED).signed_in_by_me && instance(&view, USED).can_sign_out);
    let view = last_view(&mut owner, w.here).await;
    assert_eq!(
        instance(&view, USED).signed_in_by_email.as_deref(),
        Some("member@apas.example")
    );
    assert_eq!(instance(&view, OTHER).signed_in_by_email, None);
    let commands = w.commands(&mut daemon, w.here).await;
    let asked: Vec<_> = commands.iter().map(|command| &command.action).collect();
    assert_eq!(asked, [&sign_out(OTHER), &cancel(FREE)]);
    assert_eq!(w.audit_rows().await, before);

    // Cancelled, and started again by the person themselves.
    daemon.accept(&commands[1]).await;
    daemon.report(reported(signed_out(FREE))).await;
    w.handled(&mut daemon, w.here, HERE).await;
    assert!(instance(&last_view(&mut viewer, w.here).await, FREE).can_sign_in);
    viewer.ask(w.here, None, "again", sign_in(FREE)).await;
    let command = daemon.command().await;
    assert_eq!(command.requested_by, Some(member));
    daemon.accept(&command).await;
    daemon
        .report(reported(signing_in(FREE, member, LINK)))
        .await;
    w.handled(&mut daemon, w.here, HERE).await;
    let view = last_view(&mut viewer, w.here).await;
    assert_eq!(under_way(&view, FREE), Some((true, true)));
}

/// While the database cannot be read, a login of the first report is nobody's
/// yet, and it is looked at again.
#[tokio::test]
async fn an_unreadable_database_does_not_decide_whose_a_login_is() {
    let w = world().await;
    let member = w.person("member").await;
    let mut daemon = w.daemon_here().await;
    w.join_cluster("member", &[w.here]).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    for (table, renamed, email) in [
        ("cluster_memberships", "moved_away", None),
        (
            "moved_away",
            "cluster_memberships",
            Some("member@apas.example"),
        ),
    ] {
        sqlx::query(&format!("ALTER TABLE {table} RENAME TO {renamed}"))
            .execute(&w.pool)
            .await
            .unwrap();
        daemon.report(vec![signed_in(USED, Some(member))]).await;
        w.handled(&mut daemon, w.here, HERE).await;
        let view = last_view(&mut owner, w.here).await;
        assert_eq!(instance(&view, USED).signed_in_by_email.as_deref(), email);
        assert_eq!(w.commands(&mut daemon, w.here).await, vec![]);
    }
}

/// Why a sign-out or a delete failed is for the person who asked for it, as
/// it is for a sign-in, and stays until the daemon drops it.
#[tokio::test]
async fn a_failure_is_shown_to_the_person_whose_request_failed() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    let (mut owner, _) = w.viewer(w.owner).await;
    for (index, (action, still)) in [
        (sign_in(FREE), signed_out(FREE)),
        (sign_out(FREE), signed_in(FREE, None)),
        (delete(FREE), signed_out(FREE)),
        (delete(FREE), signed_in(FREE, None)),
    ]
    .into_iter()
    .enumerate()
    {
        daemon.report(vec![still.clone()]).await;
        w.handled(&mut daemon, w.here, HERE).await;
        let request = format!("request-{index}");
        owner.ask(w.here, None, &request, action.clone()).await;
        let command = daemon.command().await;
        daemon.accept(&command).await;
        // Under way, failed, failed as before, and a failure of nothing.
        let failed = |message: &str| CodexInstanceReport {
            failure: failed(FREE, w.owner, message).failure,
            ..still.clone()
        };
        let under_way = if action == sign_in(FREE) {
            signing_in(FREE, w.owner, LINK)
        } else {
            still.clone()
        };
        for (report, expected) in [
            (under_way, None),
            (failed("The disk is full."), Some("The disk is full.")),
            (failed("The disk is full."), Some("The disk is full.")),
            (failed("Another one."), None),
        ] {
            daemon.report(vec![report]).await;
            w.handled(&mut daemon, w.here, HERE).await;
            let view = last_view(&mut owner, w.here).await;
            let shown = instance(&view, FREE).failure.as_deref();
            assert_eq!(shown, expected, "{action:?}");
        }
    }
}
