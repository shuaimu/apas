//! Decision 10: a person's logins end with their access, online and offline,
//! however it ends, and nothing else signs anyone out. And the audit history
//! of all of it.

use super::*;

const THEIRS: &str = "0000000000d0";
const SIGNING_IN: &str = "0000000000d1";
const OWNERS: &str = "0000000000d2";
const NOBODYS: &str = "0000000000d3";

/// The person's login and their sign-in under way, beside others that stay.
fn logins(person: Uuid, owner: Uuid) -> Vec<CodexInstanceReport> {
    vec![
        signed_in(THEIRS, Some(person)),
        signing_in(SIGNING_IN, person, LINK),
        signed_in(OWNERS, Some(owner)),
        signed_in(NOBODYS, None),
    ]
}

/// The machine reports [`logins`], after `person` started the sign-in.
async fn report_logins(w: &World, daemon: &mut Daemon, person: Uuid) {
    w.start_sign_in(daemon, w.here, person, SIGNING_IN).await;
    daemon.report(logins(person, w.owner)).await;
    w.handled(daemon, w.here, HERE).await;
}

/// What ending `person`'s access asks of the machine, in the server's name.
fn ended() -> Vec<(Option<Uuid>, CodexInstanceAction)> {
    vec![(None, sign_out(THEIRS)), (None, cancel(SIGNING_IN))]
}

fn asked(commands: &[CodexInstanceCommand]) -> Vec<(Option<Uuid>, CodexInstanceAction)> {
    commands
        .iter()
        .map(|command| (command.requested_by, command.action.clone()))
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum End {
    ClusterMembershipRevoked,
    MachineTakenAway,
    RemovedFromProjectByOwner,
    RemovedFromProjectByAdministrator,
    ShareRevoked,
    LeftProject,
    AccountSuspended,
    ProjectTransferredByOwner,
    ProjectTransferredByOperator,
    ProjectTransferredByAdministrator,
    ProjectSuspendedByOperator,
    ProjectSuspendedByAdministrator,
    ProjectDeleted,
}

const EVERY_END: [End; 13] = [
    End::ClusterMembershipRevoked,
    End::MachineTakenAway,
    End::RemovedFromProjectByOwner,
    End::RemovedFromProjectByAdministrator,
    End::ShareRevoked,
    End::LeftProject,
    End::AccountSuspended,
    End::ProjectTransferredByOwner,
    End::ProjectTransferredByOperator,
    End::ProjectTransferredByAdministrator,
    End::ProjectSuspendedByOperator,
    End::ProjectSuspendedByAdministrator,
    End::ProjectDeleted,
];

impl End {
    fn by_cluster(self) -> bool {
        matches!(
            self,
            End::ClusterMembershipRevoked | End::MachineTakenAway | End::AccountSuspended
        )
    }

    /// Give `person` the access that this ends.
    async fn grant(self, w: &World, name: &str, person: Uuid) {
        if self.by_cluster() {
            w.join_cluster(name, &[w.here, w.elsewhere]).await;
        } else {
            w.share_project(w.project, person).await;
        }
    }

    /// End it the way people do. A project goes to `heir`.
    pub(super) async fn happen(self, w: &World, person: Uuid, heir: Uuid) {
        let (status, text) = self.ask(w, person, heir).await;
        assert!(status.is_success(), "{self:?}: {status} {text}");
        assert!(!text.contains("\"success\":false"), "{self:?}: {text}");
    }

    async fn ask(self, w: &World, person: Uuid, heir: Uuid) -> (reqwest::StatusCode, String) {
        let owner = w.token(w.owner);
        let admin = w.admin_token().await;
        let project = w.project;
        let none = serde_json::Value::Null;
        let (token, method, path, body) = match self {
            End::ClusterMembershipRevoked => (
                owner,
                Method::DELETE,
                format!("/cluster/members/{person}"),
                none,
            ),
            End::MachineTakenAway => (
                owner,
                Method::PATCH,
                format!("/cluster/members/{person}"),
                serde_json::json!({ "allowed_machine_ids": [w.elsewhere] }),
            ),
            End::RemovedFromProjectByOwner => (
                owner,
                Method::DELETE,
                format!("/cluster/projects/{project}/members/{person}"),
                none,
            ),
            End::RemovedFromProjectByAdministrator => (
                admin,
                Method::DELETE,
                format!("/admin/projects/{project}/members/{person}"),
                none,
            ),
            End::ShareRevoked => (
                owner,
                Method::DELETE,
                format!("/share/{project}/{person}"),
                none,
            ),
            End::LeftProject => (
                w.token(person),
                Method::DELETE,
                format!("/projects/{project}/members/me"),
                none,
            ),
            End::AccountSuspended => (
                admin,
                Method::PATCH,
                format!("/admin/users/{person}"),
                serde_json::json!({ "account_status": "suspended" }),
            ),
            End::ProjectTransferredByOwner => (
                owner,
                Method::PATCH,
                format!("/projects/{project}/owner"),
                serde_json::json!({ "user_id": heir }),
            ),
            End::ProjectTransferredByOperator => (
                owner,
                Method::PATCH,
                format!("/cluster/projects/{project}/owner"),
                serde_json::json!({ "user_id": heir }),
            ),
            End::ProjectTransferredByAdministrator => (
                admin,
                Method::PATCH,
                format!("/admin/projects/{project}/owner"),
                serde_json::json!({ "user_id": heir }),
            ),
            End::ProjectSuspendedByOperator => (
                owner,
                Method::PATCH,
                format!("/cluster/projects/{project}/lifecycle"),
                serde_json::json!({ "status": "suspended" }),
            ),
            End::ProjectSuspendedByAdministrator => (
                admin,
                Method::PATCH,
                format!("/admin/projects/{project}/lifecycle"),
                serde_json::json!({ "status": "suspended" }),
            ),
            End::ProjectDeleted => (
                owner,
                Method::POST,
                format!("/projects/{project}/delete"),
                serde_json::json!({ "confirmation": project }),
            ),
        };
        w.http_answer(&token, method, &path, body).await
    }
}

/// While the machine is online: their login is signed out and their sign-in
/// cancelled at once, their page is cleared, and nobody else's login is
/// touched.
#[tokio::test]
async fn logins_end_at_once_however_access_ends() {
    for end in EVERY_END {
        let w = world().await;
        let mut daemon = w.daemon_here().await;
        let _elsewhere = w.daemon_elsewhere().await;
        let person = w.person("person").await;
        let heir = w.person("heir").await;
        end.grant(&w, "person", person).await;
        w.share_project(w.project, heir).await;
        report_logins(&w, &mut daemon, person).await;
        assert_eq!(
            w.commands(&mut daemon, w.here).await,
            vec![],
            "{end:?}: they have access"
        );
        let (mut viewer, _) = w.viewer(person).await;
        let shown = viewer.attach(w.project).await;
        let mut seen = views(&shown, w.here);
        if end.by_cluster() {
            // Shown when they signed in.
            assert_eq!(
                w.state
                    .sessions
                    .codex_machines_shown_to(&w.connections(person)[0]),
                vec![w.here]
            );
        } else {
            assert!(seen.pop().unwrap().accessible, "{end:?}");
        }

        end.happen(&w, person, heir).await;
        assert_eq!(
            asked(&w.commands(&mut daemon, w.here).await),
            ended(),
            "{end:?}"
        );
        let cleared = viewer
            .next(&format!("the machine to be cleared: {end:?}"), |frame| {
                matches!(frame, ServerToWeb::CodexInstances { machine_id, .. } if *machine_id == w.here)
            })
            .await;
        assert_eq!(views(&[cleared], w.here), vec![no_view()], "{end:?}");

        // The daemon reports while it works on them. It is not asked again.
        daemon.report(logins(person, w.owner)).await;
        w.handled(&mut daemon, w.here, HERE).await;
        assert_eq!(w.commands(&mut daemon, w.here).await, vec![], "{end:?}");
    }
}

/// While the machine is offline nothing can be asked. Its first report after
/// it comes back ends them, also when the server was restarted meanwhile,
/// since only the database is asked.
#[tokio::test]
async fn logins_end_when_an_offline_machine_returns_however_access_ended() {
    for end in EVERY_END {
        let w = world().await;
        let mut daemon = w.daemon_here().await;
        let elsewhere = w.daemon_elsewhere().await;
        let person = w.person("person").await;
        let heir = w.person("heir").await;
        end.grant(&w, "person", person).await;
        w.share_project(w.project, heir).await;
        report_logins(&w, &mut daemon, person).await;
        w.disconnect(daemon, w.here).await;

        end.happen(&w, person, heir).await;
        let (mut daemon, _) = w.daemon_as(w.owner, w.here, HERE, &[], DAEMON).await;
        assert_eq!(w.commands(&mut daemon, w.here).await, vec![], "{end:?}");
        daemon.report(logins(person, w.owner)).await;
        w.handled(&mut daemon, w.here, HERE).await;
        assert_eq!(
            asked(&w.commands(&mut daemon, w.here).await),
            ended(),
            "{end:?}"
        );
        drop(elsewhere);
    }
}

/// The new owner of a project loses the login they had as its member, unless
/// something else keeps it.
#[tokio::test]
async fn a_new_project_owner_is_checked_like_its_members() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    let heir = w.person("heir").await;
    w.share_project(w.project, heir).await;
    report_logins(&w, &mut daemon, heir).await;
    End::ProjectTransferredByOwner.happen(&w, heir, heir).await;
    assert_eq!(asked(&w.commands(&mut daemon, w.here).await), ended());
}

/// Losing one of several ways to the machine signs nobody out. Losing the last
/// one does, also when something else of the same owner's is still shared.
#[tokio::test]
async fn a_login_stays_until_the_last_way_to_the_machine_ends() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    let (mut elsewhere, _) = w
        .daemon_as(w.owner, w.elsewhere, ELSEWHERE, &[], DAEMON)
        .await;
    let person = w.person("person").await;
    let second = w.project_of(w.owner, w.owner).await;
    let only_elsewhere = w.project_of(w.owner, w.owner).await;
    for (daemon, projects) in [
        (&mut daemon, vec![listed(&w.project), listed(&second)]),
        (&mut elsewhere, vec![listed(&only_elsewhere)]),
    ] {
        daemon.send(&DaemonToServer::Heartbeat { projects }).await;
    }
    for project in [w.project, second, only_elsewhere] {
        w.share_project(project, person).await;
    }
    w.join_cluster("person", &[w.here, w.elsewhere]).await;
    w.handled(&mut elsewhere, w.elsewhere, ELSEWHERE).await;
    report_logins(&w, &mut daemon, person).await;

    // One share ends, then the machine in the cluster, but not the other one.
    for end in [End::RemovedFromProjectByOwner, End::MachineTakenAway] {
        end.happen(&w, person, person).await;
        daemon.report(logins(person, w.owner)).await;
        w.handled(&mut daemon, w.here, HERE).await;
        assert_eq!(w.commands(&mut daemon, w.here).await, vec![], "{end:?}");
    }
    // They still have the owner's other machine and a project on it.
    w.http(
        &w.token(w.owner),
        Method::DELETE,
        &format!("/cluster/projects/{second}/members/{person}"),
        serde_json::Value::Null,
    )
    .await;
    assert_eq!(asked(&w.commands(&mut daemon, w.here).await), ended());
}

/// A project that is stopped, or on a machine that is away, still leads
/// there. So does one that the daemon left out of its list a moment ago, as
/// one that could not read its registry does.
#[tokio::test]
async fn a_project_leads_to_the_machine_while_it_is_there() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    let person = w.person("person").await;
    w.share_project(w.project, person).await;
    // The sign-in is left out: it does not last for the hours of this test.
    let login = || vec![signed_in(THEIRS, Some(person))];
    // Listed, and not running.
    daemon.report(login()).await;
    w.handled(&mut daemon, w.here, HERE).await;
    access_changed(&w.state, &[person]).await;
    assert_eq!(w.commands(&mut daemon, w.here).await, vec![], "stopped");

    // The machine is away, and comes back without any project.
    w.disconnect(daemon, w.here).await;
    access_changed(&w.state, &[person]).await;
    let (daemon, _) = w.daemon_as(w.owner, w.here, HERE, &[], DAEMON).await;
    w.state
        .sessions
        .let_codex_time_pass(&w.here, Duration::from_secs(3500));
    let report = |daemon: Daemon| async {
        let mut daemon = daemon;
        daemon.report(login()).await;
        w.handled(&mut daemon, w.here, HERE).await;
        let commands = w.commands(&mut daemon, w.here).await;
        (daemon, commands)
    };
    let (mut daemon, commands) = report(daemon).await;
    assert_eq!(commands, vec![], "left out for less than an hour");

    // Listed again, and then gone for good.
    for projects in [vec![listed(&w.project)], vec![]] {
        daemon.send(&DaemonToServer::Heartbeat { projects }).await;
    }
    w.handled(&mut daemon, w.here, HERE).await;
    let (daemon, commands) = report(daemon).await;
    assert_eq!(commands, vec![], "left out just now");
    let an_hour = Duration::from_secs(3600);
    w.state.sessions.let_codex_time_pass(&w.here, an_hour);

    // Except that one of its tabs belongs there, or that nobody can tell.
    let session = w.project;
    let folder = w.root.join("sessions").join(session.to_string());
    std::fs::create_dir_all(folder.join("panes.json")).unwrap();
    let (daemon, commands) = report(daemon).await;
    assert_eq!(commands, vec![], "unreadable");
    std::fs::remove_dir(folder.join("panes.json")).unwrap();
    let save = |machine_id| {
        let panes = vec![tabs::tab(1, machine_id, None)];
        let storage = w.state.storage.clone();
        async move { storage.save_pane_list(&session, &panes).await.unwrap() }
    };
    save(w.here).await;
    let (daemon, commands) = report(daemon).await;
    assert_eq!(commands, vec![], "a tab");
    save(w.elsewhere).await;
    let (_daemon, commands) = report(daemon).await;
    let signed_out = vec![(None, sign_out(THEIRS))];
    assert_eq!(asked(&commands), signed_out, "a tab of another machine");
}

/// Something that fails after the change was made does not keep the login.
#[tokio::test]
async fn logins_end_also_when_the_request_then_fails() {
    for end in EVERY_END {
        let w = world().await;
        let mut daemon = w.daemon_here().await;
        let _elsewhere = w.daemon_elsewhere().await;
        let person = w.person("person").await;
        let heir = w.person("heir").await;
        end.grant(&w, "person", person).await;
        w.share_project(w.project, heir).await;
        report_logins(&w, &mut daemon, person).await;
        sqlx::query("ALTER TABLE autonomous_workers RENAME TO moved_away")
            .execute(&w.pool)
            .await
            .unwrap();
        let (status, _) = end.ask(&w, person, heir).await;
        assert!(status.is_server_error(), "{end:?}: {status}");
        assert_eq!(
            asked(&w.commands(&mut daemon, w.here).await),
            ended(),
            "{end:?}"
        );
    }
}

/// Adding a member who is one already can take a machine away from them.
#[tokio::test]
async fn adding_a_member_again_ends_what_that_takes_away() {
    for fails in [false, true] {
        let w = world().await;
        let mut daemon = w.daemon_here().await;
        let _elsewhere = w.daemon_elsewhere().await;
        let person = w.person("person").await;
        w.join_cluster("person", &[w.here, w.elsewhere]).await;
        report_logins(&w, &mut daemon, person).await;
        if fails {
            sqlx::query("ALTER TABLE autonomous_workers RENAME TO moved_away")
                .execute(&w.pool)
                .await
                .unwrap();
        }
        let body = serde_json::json!({
            "email": "person@apas.example",
            "allowed_machine_ids": [w.elsewhere],
        });
        let (status, _) = w
            .http_answer(&w.token(w.owner), Method::POST, "/cluster/members", body)
            .await;
        assert_eq!(status.is_server_error(), fails);
        assert_eq!(asked(&w.commands(&mut daemon, w.here).await), ended());
    }
}

/// The two answers that mean "nothing left" end the matter: nothing is logged
/// as a refusal and nobody is asked again, whatever the machine reports. Any
/// other refusal is asked again after ten minutes. A sign-out that is
/// accepted again and again is recorded once.
#[tokio::test]
async fn a_machine_with_nothing_left_to_end_is_not_asked_again() {
    let daemons = include_str!("../../../../client-cli/src/codex_instances/service.rs");
    for text in [ALREADY_SIGNED_OUT, NO_SIGN_IN] {
        assert!(daemons.contains(&format!("\"{text}\"")), "{text}");
    }
    let accepted = Receipt {
        accepted: true,
        reason: None,
        instance_id: None,
    };
    for (sign_out_answer, cancel_answer, again) in [
        (refused(ALREADY_SIGNED_OUT), refused(NO_SIGN_IN), false),
        (refused(NO_SIGN_IN), refused(ALREADY_SIGNED_OUT), true),
        (accepted.clone(), accepted, true),
    ] {
        let w = world().await;
        let mut daemon = w.daemon_here().await;
        let person = w.person("person").await;
        w.join_cluster("person", &[w.here]).await;
        report_logins(&w, &mut daemon, person).await;
        End::ClusterMembershipRevoked
            .happen(&w, person, person)
            .await;
        let mut commands = w.commands(&mut daemon, w.here).await;
        for round in 1..=3 {
            assert_eq!(asked(&commands), ended(), "round {round}");
            for (command, answer) in commands.iter().zip([&sign_out_answer, &cancel_answer]) {
                daemon.answer(&command.request_id, answer.clone()).await;
            }
            // Before the ten minutes are over, and after.
            daemon.report(logins(person, w.owner)).await;
            w.handled(&mut daemon, w.here, HERE).await;
            assert_eq!(w.commands(&mut daemon, w.here).await, vec![]);
            w.state
                .sessions
                .let_codex_time_pass(&w.here, Duration::from_secs(600));
            daemon.report(logins(person, w.owner)).await;
            w.handled(&mut daemon, w.here, HERE).await;
            commands = w.commands(&mut daemon, w.here).await;
            assert_eq!(!commands.is_empty(), again, "round {round}");
            if !again {
                break;
            }
        }
        let recorded = w
            .audit_rows()
            .await
            .iter()
            .filter(|row| row.1 == "codex_instance_signed_out")
            .count();
        assert_eq!(recorded, usize::from(sign_out_answer.accepted));
    }
}

/// Neither where access changes nor at a report does a failed read sign
/// anyone out or clear a page.
#[tokio::test]
async fn a_database_error_ends_nothing() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    let person = w.person("person").await;
    w.join_cluster("person", &[w.here]).await;
    report_logins(&w, &mut daemon, person).await;
    let (mut viewer, _) = w.viewer(person).await;
    let rename = |from: &'static str, to: &'static str| {
        let pool = w.pool.clone();
        async move {
            sqlx::query(&format!("ALTER TABLE {from} RENAME TO {to}"))
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    rename("cluster_memberships", "moved_away").await;
    access_changed(&w.state, &[person]).await;
    daemon.report(logins(person, w.owner)).await;
    w.handled(&mut daemon, w.here, HERE).await;
    assert_eq!(w.commands(&mut daemon, w.here).await, vec![]);
    assert!(!viewer.so_far().await.iter().any(is_codex_frame));

    // The next report after the database is back finds that it did end. Their
    // page is looked at again without one.
    rename("moved_away", "cluster_memberships").await;
    sqlx::query("UPDATE cluster_memberships SET status = 'revoked'")
        .execute(&w.pool)
        .await
        .unwrap();
    let cleared = viewer
        .next("the machine to be cleared", is_codex_frame)
        .await;
    assert_eq!(views(&[cleared], w.here), vec![no_view()]);
    daemon.report(logins(person, w.owner)).await;
    w.handled(&mut daemon, w.here, HERE).await;
    assert_eq!(asked(&w.commands(&mut daemon, w.here).await), ended());
}

/// A sign-in can complete before its cancellation arrives. The login it
/// leaves is ended too, and a later login of the same person is not mistaken
/// for one that was already dealt with.
#[tokio::test]
async fn a_sign_in_that_completes_after_access_ended_is_signed_out() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    let person = w.person("person").await;
    w.join_cluster("person", &[w.here]).await;
    w.start_sign_in(&mut daemon, w.here, person, THEIRS).await;
    daemon.report(vec![signing_in(THEIRS, person, LINK)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    End::ClusterMembershipRevoked
        .happen(&w, person, person)
        .await;
    assert_eq!(
        asked(&w.commands(&mut daemon, w.here).await),
        vec![(None, cancel(THEIRS))]
    );
    for _ in 0..2 {
        daemon.report(vec![signed_in(THEIRS, Some(person))]).await;
        w.handled(&mut daemon, w.here, HERE).await;
        assert_eq!(
            asked(&w.commands(&mut daemon, w.here).await),
            vec![(None, sign_out(THEIRS))]
        );
        daemon.report(vec![signed_out(THEIRS)]).await;
        w.handled(&mut daemon, w.here, HERE).await;
        assert_eq!(w.commands(&mut daemon, w.here).await, vec![]);
    }
}

/// One row for each accepted change, in the machine owner's cluster, with
/// ids only. A refused one leaves none.
#[tokio::test]
async fn the_audit_history_has_every_change_and_nothing_private() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    let member = w.person("member").await;
    w.join_cluster("member", &[w.here]).await;
    // Logins found at the first report are of any age and record nothing.
    daemon
        .report(vec![signed_out(THEIRS), signed_in(OWNERS, Some(w.owner))])
        .await;
    w.handled(&mut daemon, w.here, HERE).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    let (mut other, _) = w.viewer(member).await;

    owner.ask(w.here, None, "add", add(NAME)).await;
    let command = daemon.command().await;
    daemon
        .answer(
            &command.request_id,
            Receipt {
                accepted: true,
                reason: None,
                instance_id: Some(SIGNING_IN.to_string()),
            },
        )
        .await;
    owner.ask(w.here, None, "refused", add(NAME)).await;
    let command = daemon.command().await;
    daemon.answer(&command.request_id, refused(NAME)).await;
    owner
        .ask(w.here, None, "rename", rename(THEIRS, NAME))
        .await;
    let command = daemon.command().await;
    daemon.accept(&command).await;
    other.ask(w.here, None, "sign-in", sign_in(THEIRS)).await;
    let command = daemon.command().await;
    daemon.accept(&command).await;
    daemon.report(vec![signing_in(THEIRS, member, LINK)]).await;
    let completed = vec![
        signed_in(THEIRS, Some(member)),
        signed_in(OWNERS, Some(w.owner)),
    ];
    daemon.report(completed.clone()).await;
    // The same login in another report is no new sign-in, nor is the
    // owner's, which was missing from the report before.
    daemon.report(completed).await;
    w.handled(&mut daemon, w.here, HERE).await;
    owner.ask(w.here, None, "sign-out", sign_out(OWNERS)).await;
    let command = daemon.command().await;
    daemon.accept(&command).await;
    owner.ask(w.here, None, "delete", delete(OWNERS)).await;
    let command = daemon.command().await;
    daemon.accept(&command).await;
    End::ClusterMembershipRevoked
        .happen(&w, member, member)
        .await;
    let command = daemon.command().await;
    daemon.accept(&command).await;
    w.handled(&mut daemon, w.here, HERE).await;

    let (owner_id, member_id) = (w.owner.to_string(), member.to_string());
    let row = |actor: &str, action: &str, id: &str, more: serde_json::Value| {
        let mut details = serde_json::json!({ "machine_id": w.here, "instance_id": id });
        details
            .as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        (
            actor.to_string(),
            format!("codex_instance_{action}"),
            "cluster".to_string(),
            owner_id.clone(),
            details,
        )
    };
    let none = serde_json::json!({});
    assert_eq!(
        w.audit_rows().await,
        vec![
            row(&owner_id, "added", SIGNING_IN, none.clone()),
            row(&owner_id, "renamed", THEIRS, none.clone()),
            row(
                &member_id,
                "sign_in_started",
                THEIRS,
                serde_json::json!({ "notice": CODEX_SIGN_IN_NOTICE_VERSION })
            ),
            row(&member_id, "signed_in", THEIRS, none.clone()),
            row(&owner_id, "signed_out", OWNERS, none.clone()),
            row(&owner_id, "deleted", OWNERS, none),
            row(
                &owner_id,
                "signed_out",
                THEIRS,
                serde_json::json!({ "source": "access_ended", "user_id": member })
            ),
        ]
    );
    // In the cluster's own history, for its operator.
    let cluster: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM admin_audit_events WHERE action LIKE 'codex_%' AND cluster_user_id = ?",
    )
    .bind(&owner_id)
    .fetch_one(&w.pool)
    .await
    .unwrap();
    assert_eq!(cluster, 7);

    // Nothing private anywhere in the database, whatever the table.
    drop(owner);
    sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(&w.pool)
        .await
        .unwrap();
    let stored: Vec<u8> = std::fs::read_dir(&w.root)
        .unwrap()
        .flat_map(|file| std::fs::read(file.unwrap().path()).unwrap_or_default())
        .collect();
    for value in [NAME, CHATGPT_EMAIL, USER_CODE, LINK] {
        assert!(
            !stored
                .windows(value.len())
                .any(|window| window == value.as_bytes()),
            "{value} was stored"
        );
    }
    assert!(stored
        .windows(owner_id.len())
        .any(|window| window == owner_id.as_bytes()));
}
