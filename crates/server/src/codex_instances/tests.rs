//! Every test here talks to a running server the way its peers do: daemons,
//! project runtimes and viewers over their sockets, and people's changes to
//! shares and accounts over HTTP. What a rule refuses must not have reached
//! the machine, which is read from the machine's own socket.

use super::*;
use crate::config::Config;
use crate::db::{Database, Session, User};
use crate::routes::auth::Claims;
use crate::routes::system_admin;
use futures::{stream::SplitSink, SinkExt, StreamExt};
use jsonwebtoken::{encode, EncodingKey, Header};
use reqwest::Method;
use serde::{de::DeserializeOwned, Serialize};
use shared::{
    CliToServer, CodexAccountLabel, CodexDeviceCode, CodexInstanceCommand, CodexPendingSignIn,
    CodexSignInFailure, DaemonToServer, MachineInfo, MachineProjectInfo, PaneConfig, PaneKind,
    PaneMode, Provider, ServerToCli, ServerToDaemon,
};
use sqlx::{Row, SqlitePool};
use std::path::PathBuf;
use tokio::sync::mpsc;
use tokio_tungstenite::{connect_async, tungstenite::Message as Frame};

mod access_ends;
mod log;
mod people;
mod rules;
mod tabs;
mod views;

const HERE: &str = "zoo-005";
const ELSEWHERE: &str = "zoo-006";
const WAIT: Duration = Duration::from_secs(10);

/// Values that must reach only the people they are for, and no log or row.
const NAME: &str = "Quagga login";
const CHATGPT_EMAIL: &str = "chatgpt-person@openai.example";
const USER_CODE: &str = "WXYZ-12345";
const LINK: &str = "https://auth.openai.com/codex/device";

const CODEX: &str = CODEX_INSTANCES_CAPABILITY;
const DAEMON: &[&str] = &[
    CODEX,
    shared::PROJECT_INSTANCES_CAPABILITY,
    shared::PROJECT_POLICY_CAPABILITY,
];
const OLDER_DAEMON: &[&str] = &[
    shared::PROJECT_INSTANCES_CAPABILITY,
    shared::PROJECT_POLICY_CAPABILITY,
];
const WEB: &[&str] = &[
    CODEX,
    shared::PROJECT_INSTANCES_CAPABILITY,
    shared::PROJECT_POLICY_CAPABILITY,
    shared::PROJECT_OPEN_STATE_CAPABILITY,
];
const OLDER_WEB: &[&str] = &[
    shared::PROJECT_INSTANCES_CAPABILITY,
    shared::PROJECT_POLICY_CAPABILITY,
];

// ---------------------------------------------------------------------------
// Peers
// ---------------------------------------------------------------------------

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

/// One client socket. Its frames are read in a task, so a peer nobody reads
/// from never holds the server up.
struct Peer<In> {
    sink: SplitSink<Socket, Frame>,
    reader: tokio::task::JoinHandle<()>,
    frames: mpsc::UnboundedReceiver<(String, In)>,
    /// Every frame taken so far, as it came over the wire.
    raw: String,
}

/// Dropping a peer closes its socket, which needs both halves gone.
impl<In> Drop for Peer<In> {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl<In: DeserializeOwned + Send + 'static> Peer<In> {
    async fn connect(url: String) -> Self {
        let (socket, _) = connect_async(url).await.unwrap();
        let (sink, mut stream) = socket.split();
        let (tx, frames) = mpsc::unbounded_channel();
        let reader = tokio::spawn(async move {
            while let Some(Ok(frame)) = stream.next().await {
                if let Frame::Text(text) = frame {
                    let parsed = serde_json::from_str(&text).expect("a frame this build knows");
                    if tx.send((text.to_string(), parsed)).is_err() {
                        return;
                    }
                }
            }
        });
        Self {
            sink,
            reader,
            frames,
            raw: String::new(),
        }
    }

    async fn send(&mut self, message: &impl Serialize) {
        self.send_text(serde_json::to_string(message).unwrap())
            .await;
    }

    async fn send_text(&mut self, text: String) {
        self.sink.send(Frame::Text(text.into())).await.unwrap();
    }

    /// Every frame up to and including the first that `last` accepts.
    async fn until(&mut self, what: &str, last: impl Fn(&In) -> bool) -> Vec<In> {
        let mut received = Vec::new();
        loop {
            let (text, frame) = tokio::time::timeout(WAIT, self.frames.recv())
                .await
                .unwrap_or_else(|_| panic!("timed out waiting for {what}"))
                .unwrap_or_else(|| panic!("the socket closed before {what}"));
            self.raw.push_str(&text);
            self.raw.push('\n');
            let done = last(&frame);
            received.push(frame);
            if done {
                return received;
            }
        }
    }

    async fn next(&mut self, what: &str, pick: impl Fn(&In) -> bool) -> In {
        self.until(what, pick).await.pop().unwrap()
    }
}

type Daemon = Peer<ServerToDaemon>;
type Cli = Peer<ServerToCli>;
type Viewer = Peer<ServerToWeb>;

#[derive(Debug, Clone, PartialEq)]
struct Receipt {
    accepted: bool,
    reason: Option<String>,
    instance_id: Option<String>,
}

fn refused(reason: impl Into<String>) -> Receipt {
    Receipt {
        accepted: false,
        reason: Some(reason.into()),
        instance_id: None,
    }
}

fn is_codex_frame(frame: &ServerToWeb) -> bool {
    matches!(
        frame,
        ServerToWeb::CodexInstances { .. } | ServerToWeb::CodexInstanceReceipt { .. }
    )
}

fn views(frames: &[ServerToWeb], machine: Uuid) -> Vec<CodexInstancesView> {
    frames
        .iter()
        .filter_map(|frame| match frame {
            ServerToWeb::CodexInstances { machine_id, view } if *machine_id == machine => {
                Some((**view).clone())
            }
            _ => None,
        })
        .collect()
}

impl Viewer {
    /// Everything the server queued for this viewer before now.
    async fn so_far(&mut self) -> Vec<ServerToWeb> {
        self.send(&WebToServer::Heartbeat).await;
        self.until("the heartbeat's echo", |frame| {
            matches!(frame, ServerToWeb::Heartbeat)
        })
        .await
    }

    /// The first view of `machine` from now on that `pick` accepts.
    async fn view(
        &mut self,
        machine: Uuid,
        what: &str,
        pick: impl Fn(&CodexInstancesView) -> bool,
    ) -> CodexInstancesView {
        let frame = self
            .next(what, |frame| {
                matches!(frame, ServerToWeb::CodexInstances { machine_id, view }
                    if *machine_id == machine && pick(view))
            })
            .await;
        views(&[frame], machine).remove(0)
    }

    async fn ask(
        &mut self,
        machine_id: Uuid,
        session_id: Option<Uuid>,
        request_id: &str,
        action: CodexInstanceAction,
    ) {
        self.send(&WebToServer::ChangeCodexInstance {
            machine_id,
            session_id,
            request_id: request_id.to_string(),
            action,
        })
        .await;
    }

    async fn receipt(&mut self, request: &str) -> Receipt {
        let frame = self
            .next(&format!("the answer to {request}"), |frame| {
                matches!(frame, ServerToWeb::CodexInstanceReceipt { request_id, .. }
                    if request_id == request)
            })
            .await;
        match frame {
            ServerToWeb::CodexInstanceReceipt {
                accepted,
                reason,
                instance_id,
                ..
            } => Receipt {
                accepted,
                reason,
                instance_id,
            },
            _ => unreachable!(),
        }
    }

    async fn attach(&mut self, session_id: Uuid) -> Vec<ServerToWeb> {
        self.send(&WebToServer::AttachSession { session_id }).await;
        self.so_far().await
    }
}

impl Daemon {
    async fn report(&mut self, instances: Vec<CodexInstanceReport>) {
        self.send(&DaemonToServer::CodexInstances {
            report: Box::new(CodexMachineReport {
                unavailable_reason: None,
                instances,
            }),
        })
        .await;
    }

    async fn command(&mut self) -> CodexInstanceCommand {
        match self
            .next("a command", |frame| {
                matches!(frame, ServerToDaemon::CodexInstance { .. })
            })
            .await
        {
            ServerToDaemon::CodexInstance { command } => *command,
            _ => unreachable!(),
        }
    }

    async fn answer(&mut self, request_id: &str, receipt: Receipt) {
        self.send(&DaemonToServer::CodexInstanceReceipt {
            request_id: request_id.to_string(),
            accepted: receipt.accepted,
            reason: receipt.reason,
            instance_id: receipt.instance_id,
        })
        .await;
    }

    async fn accept(&mut self, command: &CodexInstanceCommand) {
        self.answer(
            &command.request_id,
            Receipt {
                accepted: true,
                reason: None,
                instance_id: None,
            },
        )
        .await;
    }
}

// ---------------------------------------------------------------------------
// The world
// ---------------------------------------------------------------------------

/// `owner` has two machines and a project that only the first one lists.
struct World {
    state: AppState,
    address: std::net::SocketAddr,
    server: tokio::task::JoinHandle<()>,
    root: PathBuf,
    pool: SqlitePool,
    owner: Uuid,
    /// The machine that lists the project.
    here: Uuid,
    /// The owner's other machine.
    elsewhere: Uuid,
    /// The project, which is also its session's id.
    project: Uuid,
}

impl Drop for World {
    fn drop(&mut self) {
        self.server.abort();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

async fn serve(state: &AppState) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let router = crate::routes::create_router(state.clone());
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (address, server)
}

async fn world() -> World {
    let root = std::env::temp_dir().join(format!("apas-codex-instances-{}", Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let db_path = root.join("apas.db");
    let db = Database::new(&db_path.to_string_lossy()).await.unwrap();
    db.run_migrations().await.unwrap();
    let mut config = Config::default();
    config.database.path = db_path.to_string_lossy().into_owned();
    config.system_admin.bootstrap_password = "codex-test-bootstrap".to_string();
    // By default the server mails through this machine's own `sendmail`.
    config.smtp.enabled = false;
    system_admin::seed_system_admin(&db, &config.system_admin)
        .await
        .unwrap();
    let state = AppState::new(db, config);
    let (address, server) = serve(&state).await;
    let pool = SqlitePool::connect(&format!("sqlite://{}", db_path.display()))
        .await
        .unwrap();
    let mut world = World {
        state,
        address,
        server,
        root,
        pool,
        owner: Uuid::nil(),
        here: Uuid::new_v4(),
        elsewhere: Uuid::new_v4(),
        project: Uuid::nil(),
    };
    world.owner = world.person("owner").await;
    world.project = world.project_of(world.owner, world.owner).await;
    world
}

impl World {
    /// A new server process on the same database. Every peer connects again.
    async fn restart(&mut self) {
        self.server.abort();
        self.state = AppState::new(self.state.db.clone(), self.state.config.clone());
        (self.address, self.server) = serve(&self.state).await;
    }

    async fn person(&self, name: &str) -> Uuid {
        let id = Uuid::new_v4();
        self.state
            .db
            .create_user(&User {
                id: id.to_string(),
                email: format!("{name}@apas.example"),
                password_hash: "hash".to_string(),
                created_at: None,
                cluster_role: "user".to_string(),
                account_status: "active".to_string(),
            })
            .await
            .unwrap();
        id
    }

    /// A project `owner` owns, with a session that `host` hosts.
    async fn project_of(&self, owner: Uuid, host: Uuid) -> Uuid {
        let project = Uuid::new_v4();
        self.state
            .db
            .authorize_project_registration(&project.to_string(), &owner.to_string())
            .await
            .unwrap();
        self.state
            .db
            .create_session(&Session {
                id: project.to_string(),
                user_id: host.to_string(),
                cli_client_id: None,
                working_dir: Some("/work/project".to_string()),
                hostname: Some(HERE.to_string()),
                status: "active".to_string(),
                created_at: None,
                updated_at: None,
                is_paused: false,
                project_id: Some(project.to_string()),
                git_remote: None,
                git_remote_url: None,
            })
            .await
            .unwrap();
        project
    }

    fn token(&self, user: Uuid) -> String {
        self.token_of(&user.to_string(), None, None)
    }

    fn token_of(&self, sub: &str, kind: Option<&str>, version: Option<i64>) -> String {
        encode(
            &Header::default(),
            &Claims {
                sub: sub.to_string(),
                exp: (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp() as usize,
                device_session_id: None,
                token_kind: kind.map(str::to_string),
                credential_version: version,
            },
            &EncodingKey::from_secret(self.state.config.auth.jwt_secret.as_bytes()),
        )
        .unwrap()
    }

    async fn admin_token(&self) -> String {
        let credential = self
            .state
            .db
            .get_system_admin_credential()
            .await
            .unwrap()
            .unwrap();
        self.token_of(
            system_admin::SYSTEM_ADMIN_SUBJECT,
            Some(system_admin::SYSTEM_ADMIN_TOKEN_KIND),
            Some(credential.credential_version),
        )
    }

    /// A change made over HTTP, which must succeed.
    async fn http(&self, token: &str, method: Method, path: &str, body: serde_json::Value) {
        let (status, text) = self.http_answer(token, method, path, body).await;
        assert!(status.is_success(), "{path}: {status} {text}");
        assert!(!text.contains("\"success\":false"), "{path}: {text}");
    }

    async fn http_answer(
        &self,
        token: &str,
        method: Method,
        path: &str,
        body: serde_json::Value,
    ) -> (reqwest::StatusCode, String) {
        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .request(method, format!("http://{}{path}", self.address))
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .unwrap();
        (response.status(), response.text().await.unwrap())
    }

    /// Add `person` to the owner's cluster, for `machines` only.
    async fn join_cluster(&self, name: &str, machines: &[Uuid]) {
        self.http(
            &self.token(self.owner),
            Method::POST,
            "/cluster/members",
            serde_json::json!({
                "email": format!("{name}@apas.example"),
                "allowed_machine_ids": machines,
            }),
        )
        .await;
    }

    async fn share_project(&self, project: Uuid, person: Uuid) {
        self.http(
            &self.token(self.owner),
            Method::POST,
            &format!("/cluster/projects/{project}/members"),
            serde_json::json!({ "user_id": person }),
        )
        .await;
    }

    async fn daemon_as(
        &self,
        account: Uuid,
        machine: Uuid,
        host: &str,
        projects: &[Uuid],
        capabilities: &[&str],
    ) -> (Daemon, Vec<String>) {
        let mut daemon = Daemon::connect(format!("ws://{}/ws/daemon", self.address)).await;
        daemon
            .send(&DaemonToServer::Register {
                token: self.token(account),
                machine: machine_info(machine, host),
                projects: projects.iter().map(listed).collect(),
                capabilities: owned(capabilities),
            })
            .await;
        let registered = daemon
            .next("the registration", |frame| {
                matches!(frame, ServerToDaemon::Registered { .. })
            })
            .await;
        let ServerToDaemon::Registered {
            negotiated_capabilities,
            ..
        } = registered
        else {
            unreachable!()
        };
        (daemon, negotiated_capabilities)
    }

    /// The owner's daemon on the machine that lists the project.
    async fn daemon_here(&self) -> Daemon {
        self.daemon_as(self.owner, self.here, HERE, &[self.project], DAEMON)
            .await
            .0
    }

    /// The owner's daemon on their other machine, which does not list it.
    async fn daemon_elsewhere(&self) -> Daemon {
        self.daemon_as(self.owner, self.elsewhere, ELSEWHERE, &[], DAEMON)
            .await
            .0
    }

    /// Wait until the server has handled everything `daemon` sent, so that
    /// whatever it queued for viewers or for the daemon is queued.
    async fn handled(&self, daemon: &mut Daemon, machine: Uuid, host: &str) {
        let marker = Uuid::new_v4().to_string();
        let mut info = machine_info(machine, host);
        info.daemon_version = Some(marker.clone());
        daemon
            .send(&DaemonToServer::MachineInfoUpdate { machine: info })
            .await;
        eventually("the daemon's frames to be handled", || {
            let owner = self.state.sessions.daemon_owner(&machine).unwrap();
            self.state
                .sessions
                .get_machines_for_user(&owner)
                .iter()
                .any(|entry| entry.machine.daemon_version.as_ref() == Some(&marker))
        })
        .await;
        drop(self.state.sessions.codex_view_guard(machine).await);
    }

    /// Every Codex command queued for `daemon` before now.
    async fn commands(&self, daemon: &mut Daemon, machine: Uuid) -> Vec<CodexInstanceCommand> {
        assert!(
            self.state
                .sessions
                .send_to_daemon(&machine, ServerToDaemon::Heartbeat)
                .await
        );
        daemon
            .until("the marker", |frame| {
                matches!(frame, ServerToDaemon::Heartbeat)
            })
            .await
            .into_iter()
            .filter_map(|frame| match frame {
                ServerToDaemon::CodexInstance { command } => Some(*command),
                _ => None,
            })
            .collect()
    }

    /// Close `daemon` and wait until the server has shown that to everyone.
    async fn disconnect(&self, daemon: Daemon, machine: Uuid) {
        drop(daemon);
        eventually("the daemon to be gone", || {
            !self.state.sessions.is_daemon_connected(&machine)
        })
        .await;
        // Its socket's task shows the change right after that.
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            drop(self.state.sessions.codex_view_guard(machine).await);
        }
    }

    /// A signed-in web connection, after everything it is sent for that.
    async fn viewer(&self, user: Uuid) -> (Viewer, Vec<ServerToWeb>) {
        let (viewer, frames, _) = self.viewer_with(user, WEB).await;
        (viewer, frames)
    }

    async fn viewer_with(
        &self,
        user: Uuid,
        capabilities: &[&str],
    ) -> (Viewer, Vec<ServerToWeb>, Vec<String>) {
        let mut viewer = Viewer::connect(format!("ws://{}/ws/web", self.address)).await;
        viewer
            .send(&WebToServer::Authenticate {
                token: self.token(user),
                capabilities: owned(capabilities),
                client_kind: None,
                app_version: None,
                protocol_version: None,
            })
            .await;
        let frames = viewer.so_far().await;
        let negotiated = frames
            .iter()
            .find_map(|frame| match frame {
                ServerToWeb::Authenticated {
                    negotiated_capabilities,
                    ..
                } => Some(negotiated_capabilities.clone()),
                _ => None,
            })
            .expect("the viewer is authenticated");
        (viewer, frames, negotiated)
    }

    /// `person` asks to sign in to `id`, which was allowed, and the machine
    /// starts it.
    async fn start_sign_in(&self, daemon: &mut Daemon, machine: Uuid, person: Uuid, id: &str) {
        let sessions = &self.state.sessions;
        let requester = CodexRequester {
            connection_id: Uuid::new_v4(),
            user_id: person,
            request_id: "start-sign-in".to_string(),
        };
        sessions
            .send_codex_command(
                machine,
                sessions.daemon_owner(&machine).unwrap(),
                CodexRequestOrigin::Person(requester),
                sign_in(id),
            )
            .expect("the request goes out");
        let command = daemon.command().await;
        assert_eq!(
            (command.requested_by, &command.action),
            (Some(person), &sign_in(id))
        );
        daemon.accept(&command).await;
    }

    /// The connections of `user`.
    fn connections(&self, user: Uuid) -> Vec<Uuid> {
        self.state
            .sessions
            .codex_viewers()
            .into_iter()
            .filter(|(_, account)| *account == user)
            .map(|(connection, _)| connection)
            .collect()
    }

    /// Every audit row of this feature: actor, action, target type, target
    /// and details, oldest first.
    async fn audit_rows(&self) -> Vec<(String, String, String, String, serde_json::Value)> {
        sqlx::query(
            "SELECT actor_user_id, action, target_type, target_id, details
             FROM admin_audit_events WHERE action LIKE 'codex_%' ORDER BY id",
        )
        .fetch_all(&self.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|row| {
            (
                row.get(0),
                row.get(1),
                row.get(2),
                row.get(3),
                serde_json::from_str(&row.get::<String, _>(4)).unwrap(),
            )
        })
        .collect()
    }
}

fn owned(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

fn machine_info(machine: Uuid, host: &str) -> MachineInfo {
    MachineInfo {
        machine_id: machine,
        hostname: host.to_string(),
        os: "linux".to_string(),
        arch: "x86_64".to_string(),
        daemon_version: None,
        deepseek_backend: None,
        last_seen: None,
        providers: None,
    }
}

fn listed(project: &Uuid) -> MachineProjectInfo {
    MachineProjectInfo {
        project_id: project.to_string(),
        name: None,
        path: format!("/work/{project}"),
        preferred_machine_id: None,
        is_running: false,
        pid: None,
        memory_kb: None,
        last_error: None,
        git_remote: None,
        open_state: None,
        part: None,
        part_reason: None,
        other_hosts: Vec::new(),
    }
}

async fn eventually(what: &str, done: impl Fn() -> bool) {
    tokio::time::timeout(WAIT, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
}

// ---------------------------------------------------------------------------
// Instances
// ---------------------------------------------------------------------------

fn signed_out(id: &str) -> CodexInstanceReport {
    CodexInstanceReport {
        instance_id: id.to_string(),
        name: format!("{NAME} {id}"),
        state: CodexSignInState::SignedOut,
        signed_in_by: None,
        signed_in_at: None,
        account: None,
        pending: None,
        failure: None,
        limits: None,
        running_tabs: 0,
    }
}

fn signed_in(id: &str, person: Option<Uuid>) -> CodexInstanceReport {
    CodexInstanceReport {
        state: CodexSignInState::SignedIn,
        signed_in_by: person,
        signed_in_at: person.map(|_| "2026-12-28T17:00:00Z".to_string()),
        account: Some(CodexAccountLabel {
            email: Some(CHATGPT_EMAIL.to_string()),
            plan: Some("plus".to_string()),
        }),
        running_tabs: 2,
        ..signed_out(id)
    }
}

fn signing_in(id: &str, person: Uuid, link: &str) -> CodexInstanceReport {
    CodexInstanceReport {
        pending: Some(CodexPendingSignIn {
            requested_by: person,
            code: Some(CodexDeviceCode {
                verification_url: link.to_string(),
                user_code: USER_CODE.to_string(),
                expires_at: "2026-12-28T18:15:00Z".to_string(),
            }),
        }),
        ..signed_out(id)
    }
}

fn instance<'a>(view: &'a CodexInstancesView, id: &str) -> &'a CodexInstanceView {
    view.instances
        .iter()
        .find(|instance| instance.instance_id == id)
        .unwrap_or_else(|| panic!("{id} is not in the view"))
}

fn sign_in(id: &str) -> CodexInstanceAction {
    CodexInstanceAction::SignIn {
        instance_id: id.to_string(),
        notice: CODEX_SIGN_IN_NOTICE_VERSION,
    }
}

fn sign_out(id: &str) -> CodexInstanceAction {
    CodexInstanceAction::SignOut {
        instance_id: id.to_string(),
    }
}

fn cancel(id: &str) -> CodexInstanceAction {
    CodexInstanceAction::CancelSignIn {
        instance_id: id.to_string(),
    }
}

fn add(name: &str) -> CodexInstanceAction {
    CodexInstanceAction::Add {
        name: name.to_string(),
    }
}

fn rename(id: &str, name: &str) -> CodexInstanceAction {
    CodexInstanceAction::Rename {
        instance_id: id.to_string(),
        name: name.to_string(),
    }
}

fn delete(id: &str) -> CodexInstanceAction {
    CodexInstanceAction::Delete {
        instance_id: id.to_string(),
    }
}
