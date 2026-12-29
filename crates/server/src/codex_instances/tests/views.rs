//! Decisions 6 and 9: what each person is sent, and what leaves no trace.

use super::*;
use std::io::Write;
use std::sync::{Arc, Mutex};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt};

const FREE: &str = "0000000000b0";
const USED: &str = "0000000000b1";

fn codex_frames(frames: &[ServerToWeb]) -> usize {
    frames.iter().filter(|frame| is_codex_frame(frame)).count()
}

/// The code belongs to the person who asked for it: on every connection they
/// have, and again after they come back from OpenAI's page. Nobody else gets
/// it, the machine's owner included.
#[tokio::test]
async fn a_code_reaches_only_the_person_who_asked_for_it() {
    let w = world().await;
    let member = w.person("member").await;
    let other = w.person("other").await;
    let mut daemon = w.daemon_here().await;
    w.join_cluster("member", &[w.here]).await;
    w.join_cluster("other", &[w.here]).await;
    daemon.report(vec![signed_out(FREE)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let (mut phone, _) = w.viewer(member).await;
    let (mut desktop, _) = w.viewer(member).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    let (mut others, _) = w.viewer(other).await;

    phone.ask(w.here, None, "1", sign_in(FREE)).await;
    let command = daemon.command().await;
    assert_eq!(command.requested_by, Some(member));
    daemon.accept(&command).await;
    // The daemon has no code yet when it answers.
    daemon
        .report(vec![CodexInstanceReport {
            pending: Some(CodexPendingSignIn {
                requested_by: member,
                code: None,
            }),
            ..signed_out(FREE)
        }])
        .await;
    daemon.report(vec![signing_in(FREE, member, LINK)]).await;
    w.handled(&mut daemon, w.here, HERE).await;

    let expected = CodexDeviceCode {
        verification_url: LINK.to_string(),
        user_code: USER_CODE.to_string(),
        expires_at: "2026-12-28T18:15:00Z".to_string(),
    };
    for viewer in [&mut phone, &mut desktop] {
        let seen = views(&viewer.so_far().await, w.here);
        let signing_in: Vec<_> = seen
            .iter()
            .map(|view| view.instances[0].signing_in.clone())
            .collect();
        assert_eq!(
            signing_in[signing_in.len() - 2..],
            [
                Some(CodexSigningIn {
                    mine: true,
                    code: None
                }),
                Some(CodexSigningIn {
                    mine: true,
                    code: Some(expected.clone())
                }),
            ]
        );
    }
    // The phone's browser dropped its connection meanwhile.
    drop(phone);
    let (_phone, frames) = w.viewer(member).await;
    let seen = views(&frames, w.here);
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].instances[0].signing_in,
        Some(CodexSigningIn {
            mine: true,
            code: Some(expected)
        })
    );

    for viewer in [&mut owner, &mut others] {
        let view = views(&viewer.so_far().await, w.here).pop().unwrap();
        assert_eq!(
            view.instances[0].signing_in,
            Some(CodexSigningIn {
                mine: false,
                code: None
            })
        );
        assert!(!viewer.raw.contains(USER_CODE));
        assert!(!viewer.raw.contains(LINK));
    }

    // A failure is theirs as well.
    daemon
        .report(vec![CodexInstanceReport {
            failure: Some(CodexSignInFailure {
                requested_by: member,
                message: "The code expired.".to_string(),
            }),
            ..signed_out(FREE)
        }])
        .await;
    w.handled(&mut daemon, w.here, HERE).await;
    let view = views(&desktop.so_far().await, w.here).pop().unwrap();
    assert_eq!(
        view.instances[0].failure.as_deref(),
        Some("The code expired.")
    );
    assert_eq!(view.instances[0].signing_in, None);
    for viewer in [&mut owner, &mut others] {
        let view = views(&viewer.so_far().await, w.here).pop().unwrap();
        assert_eq!(view.instances[0].failure, None);
        assert!(!viewer.raw.contains("The code expired."));
    }
}

/// A sign-in whose link leads anywhere but OpenAI is shown without a code,
/// and can still be cancelled.
#[tokio::test]
async fn a_code_with_a_foreign_link_is_dropped() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    let (mut owner, _) = w.viewer(w.owner).await;
    w.start_sign_in(&mut daemon, w.here, w.owner, FREE).await;
    for link in [
        "https://auth.openai.com.evil.example/codex/device",
        "http://auth.openai.com/codex/device",
        "javascript:alert(1)//https://auth.openai.com/",
        "",
    ] {
        daemon.report(vec![signing_in(FREE, w.owner, link)]).await;
        let view = owner.view(w.here, "the sign-in", |_| true).await;
        assert_eq!(
            view.instances[0].signing_in,
            Some(CodexSigningIn {
                mine: true,
                code: None
            }),
            "{link}"
        );
        assert!(view.instances[0].can_cancel);
    }
    assert!(!owner.raw.contains(USER_CODE) && !owner.raw.contains("evil.example"));
    daemon.report(vec![signing_in(FREE, w.owner, LINK)]).await;
    let view = owner.view(w.here, "the good link", |_| true).await;
    assert!(view.instances[0]
        .signing_in
        .as_ref()
        .unwrap()
        .code
        .is_some());
}

/// The whole view, for the owner, a member and a project member.
#[tokio::test]
async fn a_view_says_whose_login_it_is_and_who_owns_the_machine() {
    let w = world().await;
    let member = w.person("member").await;
    let project_member = w.person("project-member").await;
    let mut daemon = w.daemon_here().await;
    w.join_cluster("member", &[w.here]).await;
    w.share_project(w.project, project_member).await;
    daemon.report(vec![signed_in(USED, Some(member))]).await;
    w.handled(&mut daemon, w.here, HERE).await;

    let (_, frames) = w.viewer(member).await;
    let mine = views(&frames, w.here);
    assert_eq!(
        mine,
        vec![CodexInstancesView {
            accessible: true,
            online: true,
            supported: true,
            is_owner: false,
            owner_email: Some("owner@apas.example".to_string()),
            unavailable_reason: None,
            can_add: false,
            instances: vec![CodexInstanceView {
                instance_id: USED.to_string(),
                name: format!("{NAME} {USED}"),
                state: CodexSignInState::SignedIn,
                signed_in_by_email: Some("member@apas.example".to_string()),
                signed_in_by_me: true,
                signed_in_at: Some("2026-12-28T17:00:00Z".to_string()),
                account: Some(CodexAccountLabel {
                    email: Some(CHATGPT_EMAIL.to_string()),
                    plan: Some("plus".to_string()),
                }),
                limits: None,
                running_tabs: 2,
                signing_in: None,
                failure: None,
                can_sign_in: false,
                can_cancel: false,
                can_sign_out: true,
                can_rename: false,
                can_delete: false,
            }],
        }]
    );

    let (_, frames) = w.viewer(w.owner).await;
    let owners = views(&frames, w.here).remove(0);
    assert!(owners.is_owner && owners.can_add);
    let shown = &owners.instances[0];
    assert!(!shown.signed_in_by_me);
    assert_eq!(
        shown.signed_in_by_email.as_deref(),
        Some("member@apas.example")
    );
    assert!(shown.can_sign_out && shown.can_rename && shown.can_delete);

    // A project member is shown it only while they look at the project.
    let (mut viewer, frames) = w.viewer(project_member).await;
    assert_eq!(codex_frames(&frames), 0);
    let theirs = views(&viewer.attach(w.project).await, w.here).remove(0);
    assert!(!theirs.is_owner && !theirs.instances[0].can_sign_out);
    // The machine stops listing the project, and lists it again.
    daemon
        .send(&DaemonToServer::Heartbeat { projects: vec![] })
        .await;
    let view = viewer.view(w.here, "the end of access", |_| true).await;
    assert_eq!(view, no_view());
    daemon
        .send(&DaemonToServer::Heartbeat {
            projects: vec![listed(&w.project)],
        })
        .await;
    let view = viewer.view(w.here, "the machine again", |_| true).await;
    assert_eq!(view, theirs);
    // An unchanged heartbeat sends nothing.
    daemon
        .send(&DaemonToServer::Heartbeat {
            projects: vec![listed(&w.project)],
        })
        .await;
    w.handled(&mut daemon, w.here, HERE).await;
    assert_eq!(codex_frames(&viewer.so_far().await), 0);
}

/// Unknown is not empty, and a machine that is away keeps its last list.
#[tokio::test]
async fn an_unreported_list_is_not_shown_and_an_offline_one_is_kept() {
    let w = world().await;
    let (mut early, frames) = w.viewer(w.owner).await;
    assert_eq!(codex_frames(&frames), 0);
    let mut daemon = w.daemon_here().await;
    w.handled(&mut daemon, w.here, HERE).await;
    assert_eq!(codex_frames(&early.so_far().await), 0, "not reported yet");

    daemon.report(vec![]).await;
    let view = early.view(w.here, "the empty list", |_| true).await;
    assert!(view.accessible && view.online && view.supported && view.can_add);
    assert_eq!(view.instances, vec![]);

    daemon
        .report(vec![signed_out(FREE), signed_in(USED, Some(w.owner))])
        .await;
    let online = early
        .view(w.here, "the list", |view| view.instances.len() == 2)
        .await;
    assert!(online.instances[0].can_sign_in && online.instances[1].can_sign_out);

    w.disconnect(daemon, w.here).await;
    let offline = early.view(w.here, "offline", |view| !view.online).await;
    assert!(offline.accessible && offline.supported && !offline.can_add);
    for (before, after) in online.instances.iter().zip(&offline.instances) {
        assert_eq!((&before.name, before.state), (&after.name, after.state));
        assert!(
            !(after.can_sign_in
                || after.can_cancel
                || after.can_sign_out
                || after.can_rename
                || after.can_delete)
        );
    }
    // Someone who signs in now sees the same.
    let (_, frames) = w.viewer(w.owner).await;
    assert_eq!(views(&frames, w.here), vec![offline]);

    let _daemon = w.daemon_here().await;
    let back = early.view(w.here, "online again", |view| view.online).await;
    assert_eq!(back, online);
}

/// A report is kept only as far as it is well formed.
#[tokio::test]
async fn a_report_is_cleaned_before_it_is_kept() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    let (mut owner, _) = w.viewer(w.owner).await;
    let mut instances = vec![
        signed_out("../../../etc"),
        signed_out("ABCDEF012345"),
        signed_out(FREE),
        CodexInstanceReport {
            name: "A second one with the same id".to_string(),
            ..signed_out(FREE)
        },
    ];
    instances.extend((0..30).map(|index| signed_out(&format!("{index:012x}"))));
    daemon.report(instances).await;
    let view = owner.view(w.here, "the list", |_| true).await;
    assert_eq!(view.instances.len(), CODEX_INSTANCES_MAX);
    assert_eq!(view.instances[0].name, format!("{NAME} {FREE}"));
    assert_eq!(view.instances[1].instance_id, format!("{:012x}", 0));
}

/// No text of a daemon's is kept or passed on longer than a real one can be.
#[tokio::test]
async fn a_daemons_texts_are_cut_to_length() {
    let w = world().await;
    let mut daemon = w.daemon_here().await;
    let (mut owner, _) = w.viewer(w.owner).await;
    // Two bytes each, so that a cut in the middle of one would panic.
    let long = "\u{e9}".repeat(100_000);
    let cut = |most: usize| "\u{e9}".repeat(most);
    let window = || {
        Some(shared::UsageLimitWindow {
            utilization: 0.5,
            resets_at: Some(long.clone()),
        })
    };
    w.start_sign_in(&mut daemon, w.here, w.owner, FREE).await;
    let report = CodexMachineReport {
        unavailable_reason: Some(long.clone()),
        instances: vec![
            CodexInstanceReport {
                name: long.clone(),
                failure: Some(CodexSignInFailure {
                    requested_by: w.owner,
                    message: long.clone(),
                }),
                ..signed_out(FREE)
            },
            CodexInstanceReport {
                signed_in_at: Some(long.clone()),
                account: Some(CodexAccountLabel {
                    email: Some(long.clone()),
                    plan: Some(long.clone()),
                }),
                limits: Some(shared::UsageLimits {
                    five_hour: window(),
                    seven_day: window(),
                    fetched_at: Some(long.clone()),
                    usage_limited: Some(shared::UsageLimited {
                        window: long.clone(),
                        resets_at: Some(long.clone()),
                        model: Some(long.clone()),
                    }),
                }),
                ..signed_in(USED, None)
            },
        ],
    };
    daemon
        .send(&DaemonToServer::CodexInstances {
            report: Box::new(report),
        })
        .await;
    let view = owner.view(w.here, "the report", |_| true).await;
    assert_eq!(view.unavailable_reason, Some(cut(500)));
    let [free, used] = &view.instances[..] else {
        panic!("expected two instances");
    };
    assert_eq!(free.name, cut(40));
    assert_eq!(free.failure, Some(cut(500)));
    assert_eq!(used.signed_in_at, None);
    let label = Some(cut(254));
    let account = used.account.as_ref().unwrap();
    assert_eq!((&account.email, &account.plan), (&label, &label));
    let limits = used.limits.as_ref().unwrap();
    let limited = limits.usage_limited.as_ref().unwrap();
    assert_eq!(Some(&limited.window), label.as_ref());
    for kept in [
        &limits.five_hour.as_ref().unwrap().resets_at,
        &limits.seven_day.as_ref().unwrap().resets_at,
        &limits.fetched_at,
        &limited.resets_at,
        &limited.model,
    ] {
        assert_eq!(kept, &label);
    }

    // A code is typed as it is, so one that is too long is not shown at all.
    w.start_sign_in(&mut daemon, w.here, w.owner, FREE).await;
    let code = |link: String, user_code: String, expires_at: &str| CodexInstanceReport {
        pending: Some(CodexPendingSignIn {
            requested_by: w.owner,
            code: Some(CodexDeviceCode {
                verification_url: link,
                user_code,
                expires_at: expires_at.to_string(),
            }),
        }),
        ..signed_out(FREE)
    };
    let good = "2026-12-28T18:15:00Z";
    for (report, shown) in [
        (code(LINK.into(), "W".repeat(32), good), true),
        (code(LINK.into(), "W".repeat(33), good), false),
        (code(LINK.into(), String::new(), good), false),
        (
            code(format!("{LINK}?{long}"), USER_CODE.into(), good),
            false,
        ),
        (code(LINK.into(), USER_CODE.into(), "soon"), false),
        (code(LINK.into(), USER_CODE.into(), good), true),
    ] {
        daemon.report(vec![report]).await;
        let view = owner.view(w.here, "the sign-in", |_| true).await;
        let signing_in = view.instances[0].signing_in.as_ref().unwrap();
        assert!(signing_in.mine);
        assert_eq!(signing_in.code.is_some(), shown);
    }

    // And the reason of an answer.
    owner.ask(w.here, None, "1", rename(FREE, "Other")).await;
    let command = daemon.command().await;
    daemon.answer(&command.request_id, refused(long)).await;
    assert_eq!(owner.receipt("1").await, refused(cut(500)));
}

/// Older peers are never sent, and never believed about, any of this.
#[tokio::test]
async fn an_older_viewer_daemon_or_cli_gets_no_new_frame() {
    let w = world().await;
    let member = w.person("member").await;

    // Daemon.
    let (mut older, negotiated) = w
        .daemon_as(w.owner, w.here, HERE, &[w.project], OLDER_DAEMON)
        .await;
    assert!(!negotiated.contains(&CODEX.to_string()));
    w.join_cluster("member", &[w.here]).await;
    let (mut owner, frames) = w.viewer(w.owner).await;
    let view = views(&frames, w.here).remove(0);
    assert!(view.accessible && view.online && !view.supported && !view.can_add);
    // What it sends anyway is not kept.
    older.report(vec![signed_in(USED, Some(member))]).await;
    owner.ask(w.here, None, "1", add("New")).await;
    owner.receipt("1").await;
    w.http(
        &w.token(w.owner),
        Method::DELETE,
        &format!("/cluster/members/{member}"),
        serde_json::Value::Null,
    )
    .await;
    w.handled(&mut older, w.here, HERE).await;
    assert_eq!(w.commands(&mut older, w.here).await, vec![]);
    owner.so_far().await;
    assert!(!owner.raw.contains(NAME));

    // The same machine updated: echoed, and its list is shown.
    let (mut daemon, negotiated) = w
        .daemon_as(w.owner, w.here, HERE, &[w.project], DAEMON)
        .await;
    assert!(negotiated.contains(&CODEX.to_string()));
    daemon.report(vec![signed_out(FREE)]).await;
    let view = owner
        .view(w.here, "the updated machine", |view| view.supported)
        .await;
    assert_eq!(view.instances.len(), 1);

    // Viewer.
    let (mut old_viewer, mut frames, negotiated) = w.viewer_with(w.owner, OLDER_WEB).await;
    assert!(!negotiated.contains(&CODEX.to_string()));
    frames.extend(old_viewer.attach(w.project).await);
    daemon.report(vec![signed_in(USED, Some(w.owner))]).await;
    owner
        .view(w.here, "the change", |view| {
            view.instances[0].instance_id == USED
        })
        .await;
    frames.extend(old_viewer.so_far().await);
    w.disconnect(daemon, w.here).await;
    frames.extend(old_viewer.so_far().await);
    assert_eq!(codex_frames(&frames), 0);
    assert!(!old_viewer.raw.contains("codex_instance"));

    // Rolled back to an older daemon: what the newer one reported is gone.
    let (_older, _) = w
        .daemon_as(w.owner, w.here, HERE, &[w.project], OLDER_DAEMON)
        .await;
    let view = owner
        .view(w.here, "the older machine", |view| {
            view.online && !view.supported
        })
        .await;
    assert_eq!(view.instances, vec![]);

    // CLI.
    for (advertised, echoed) in [
        (&[CODEX, shared::PROJECT_INSTANCES_CAPABILITY][..], true),
        (&[shared::PROJECT_INSTANCES_CAPABILITY][..], false),
    ] {
        let (_, negotiated) = tabs::register_cli(&w, w.owner, advertised).await;
        assert_eq!(negotiated.contains(&CODEX.to_string()), echoed);
    }
}

/// A daemon says itself which machine it is. When the id comes back under
/// another account, neither account is shown the other's names.
#[tokio::test]
async fn a_machine_that_changes_account_takes_no_list_with_it() {
    let w = world().await;
    let next = w.person("next-owner").await;
    let mut daemon = w.daemon_here().await;
    daemon.report(vec![signed_in(USED, Some(w.owner))]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let (mut before, _) = w.viewer(w.owner).await;
    let (mut after, _) = w.viewer(next).await;

    let (mut taken, _) = w.daemon_as(next, w.here, HERE, &[], DAEMON).await;
    assert_eq!(before.view(w.here, "the end", |_| true).await, no_view());
    after.ask(w.here, None, "early", sign_out(USED)).await;
    assert_eq!(
        after.receipt("early").await,
        refused("zoo-005 has not reported its Codex instances yet. Try again in a moment.")
    );
    w.handled(&mut taken, w.here, HERE).await;
    assert_eq!(codex_frames(&after.so_far().await), 0);
    assert!(!after.raw.contains(NAME));

    // Its own report shows it, and the login of someone without access to the
    // new owner's machine is ended.
    taken
        .report(vec![signed_in(USED, Some(w.owner)), signed_out(FREE)])
        .await;
    let view = after.view(w.here, "the new list", |_| true).await;
    assert!(view.is_owner && view.instances.len() == 2);
    assert_eq!(view.instances[0].signed_in_by_email, None);
    let command = taken.command().await;
    assert_eq!(
        (command.requested_by, command.action),
        (None, sign_out(USED))
    );
    assert_eq!(codex_frames(&before.so_far().await), 0);
}

/// One browser tab signs out of one account and into another.
#[tokio::test]
async fn a_connection_that_changes_account_drops_what_it_was_shown() {
    let w = world().await;
    let stranger = w.person("stranger").await;
    let mut daemon = w.daemon_here().await;
    daemon.report(vec![signed_in(USED, Some(w.owner))]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let (mut viewer, frames) = w.viewer(w.owner).await;
    assert_eq!(views(&frames, w.here).len(), 1);
    // One change is still waiting for the daemon's answer.
    viewer
        .ask(
            w.here,
            None,
            "before",
            CodexInstanceAction::Add {
                name: "Spare".to_string(),
            },
        )
        .await;
    assert_eq!(codex_frames(&viewer.so_far().await), 0);
    let asked = w.commands(&mut daemon, w.here).await;
    viewer
        .send(&WebToServer::Authenticate {
            token: w.token(stranger),
            capabilities: owned(WEB),
            client_kind: None,
            app_version: None,
            protocol_version: None,
        })
        .await;
    assert_eq!(
        views(&viewer.so_far().await, w.here),
        vec![no_view()],
        "the machine is cleared"
    );
    // A view that was under way for the account before does not go out.
    let connection = w.connections(stranger)[0];
    show_machine(&w.state, w.here, &[(connection, w.owner)]).await;
    let [asked] = &asked[..] else {
        panic!("expected one command, got {asked:?}");
    };
    daemon
        .send(&DaemonToServer::CodexInstanceReceipt {
            request_id: asked.request_id.clone(),
            accepted: true,
            reason: None,
            instance_id: Some(FREE.to_string()),
        })
        .await;
    daemon.report(vec![signed_out(FREE)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    assert_eq!(codex_frames(&viewer.so_far().await), 0);
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// No code, link, name or email in the server's log at any level, neither
/// while everything works nor when a frame cannot be read.
#[tokio::test]
async fn nothing_private_is_logged() {
    let captured = Captured::default();
    let writer = captured.clone();
    // As `RUST_LOG=trace` has it, with the server's own cap.
    let subscriber = tracing_subscriber::registry()
        .with(crate::without_websocket_contents("trace".into()))
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(move || writer.clone()),
        );
    // The test's runtime has one thread, so this covers the server's tasks.
    // It also takes what libraries write with `log`, as the server does: the
    // WebSocket library does.
    let _logging = subscriber.set_default();
    // While only one subscriber exists, tracing decides whether a log line is
    // ever wanted from the thread that reaches it first. A test on another
    // thread has none, and would turn the line off for this one too.
    let _second = tracing::Dispatch::new(tracing_subscriber::registry());

    let w = world().await;
    let member = w.person("member").await;
    let mut daemon = w.daemon_here().await;
    w.join_cluster("member", &[w.here]).await;
    let (mut viewer, _) = w.viewer(member).await;
    let (mut owner, _) = w.viewer(w.owner).await;
    daemon.report(vec![signed_out(FREE)]).await;
    w.handled(&mut daemon, w.here, HERE).await;
    viewer.ask(w.here, None, "1", sign_in(FREE)).await;
    let command = daemon.command().await;
    daemon.accept(&command).await;
    daemon.report(vec![signing_in(FREE, member, LINK)]).await;
    daemon
        .report(vec![signing_in(FREE, member, "https://foreign.example/")])
        .await;
    daemon.report(vec![signed_in(FREE, Some(member))]).await;
    owner.ask(w.here, None, "1", add(NAME)).await;
    let command = daemon.command().await;
    daemon.answer(&command.request_id, refused(NAME)).await;
    owner.ask(w.here, None, "2", rename(FREE, NAME)).await;
    let command = daemon.command().await;
    daemon.accept(&command).await;

    // Frames that do not parse, where the parser's own text quotes a value.
    let bad = |secret: &str| {
        let report = serde_json::to_string(&DaemonToServer::CodexInstances {
            report: Box::new(CodexMachineReport {
                unavailable_reason: None,
                instances: vec![],
            }),
        })
        .unwrap()
        .replace("[]", &format!("\"{secret}\""));
        let error = serde_json::from_str::<DaemonToServer>(&report).unwrap_err();
        assert!(error.to_string().contains(secret), "{error}");
        report
    };
    for secret in [USER_CODE, CHATGPT_EMAIL, NAME] {
        daemon.send_text(bad(secret)).await;
        let request = format!(
            "{{\"type\":\"change_codex_instance\",\"machine_id\":\"{secret}\",\"request_id\":\"3\",\
             \"action\":{{\"type\":\"delete\",\"instance_id\":\"{FREE}\"}}}}"
        );
        let error = serde_json::from_str::<WebToServer>(&request).unwrap_err();
        assert!(!error.to_string().is_empty());
        owner.send_text(request).await;
    }
    owner.send_text(format!("{USER_CODE} is not JSON")).await;
    // One that is refused before it registers.
    let mut unregistered = Daemon::connect(format!("ws://{}/ws/daemon", w.address)).await;
    unregistered.send_text(bad(USER_CODE)).await;
    w.handled(&mut daemon, w.here, HERE).await;
    owner.so_far().await;
    w.http(
        &w.token(w.owner),
        Method::DELETE,
        &format!("/cluster/members/{member}"),
        serde_json::Value::Null,
    )
    .await;
    let command = daemon.command().await;
    daemon.answer(&command.request_id, refused(NAME)).await;
    w.handled(&mut daemon, w.here, HERE).await;
    let logged = || String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    eventually("the unregistered daemon's frame", || {
        logged().contains("Failed to parse daemon registration message: data error")
    })
    .await;

    let log = logged();
    for line in [
        "Failed to parse daemon message: data error",
        "Failed to parse message: syntax error at line 1 column 1",
        "dropped a Codex sign-in code",
        "ending the Codex login of a person who lost access",
    ] {
        assert!(log.contains(line), "{line} was not logged");
    }
    for secret in [USER_CODE, LINK, "foreign.example", NAME, CHATGPT_EMAIL] {
        assert!(!log.contains(secret), "{secret} was logged");
    }
}
