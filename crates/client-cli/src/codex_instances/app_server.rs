//! A private `codex app-server` over stdio, for signing an instance in and out
//! (Decision 7 of the design).
//!
//! **This is the only file that knows Codex's message names.** They were taken
//! from the types that Codex 0.179.0 generates (`codex app-server
//! generate-ts`), all from the stable schema. Codex sends one JSON message per
//! line, JSON-RPC without the version field.
//!
//! No text from Codex is logged. An answer can hold a one-time code, and an
//! error can quote one.

use std::collections::{HashSet, VecDeque};
use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use shared::{CodexAccountLabel, CODEX_VERIFICATION_URL_PREFIX};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::CodexInstancePaths;

/// Codex's text shown to the person is cut to this many characters.
const TEXT_MAX_CHARS: usize = 200;
/// How often a silent Codex is looked at, whether it still runs.
const EXIT_CHECK: Duration = Duration::from_millis(500);

/// What the environment of a process on an instance has. A token in the
/// daemon's own environment would replace the instance's login; Codex counts an
/// empty value as unset.
fn instance_env(paths: &CodexInstancePaths) -> [(&'static str, &OsStr); 4] {
    [
        ("CODEX_HOME", paths.home.as_os_str()),
        ("CODEX_SQLITE_HOME", paths.sqlite.as_os_str()),
        ("CODEX_ACCESS_TOKEN", OsStr::new("")),
        ("CODEX_API_KEY", OsStr::new("")),
    ]
}

/// The program a Codex tab would run on this machine: the configured one, or
/// its verified host-local copy. Blocking.
#[cfg(not(test))]
pub(super) fn installed_program() -> Option<PathBuf> {
    let config = crate::config::Config::load().unwrap_or_default();
    program_at(&config.local.codex_path)
}

/// No test may pass a bare name: it would find this user's own Codex.
fn program_at(configured: &str) -> Option<PathBuf> {
    let source = if configured.contains('/') {
        PathBuf::from(configured)
    } else {
        std::env::split_paths(&std::env::var_os("PATH")?)
            .map(|dir| dir.join(configured))
            .find(|path| crate::omp_install::is_executable_file(path))?
    };
    if !crate::omp_install::is_executable_file(&source) {
        return None;
    }
    Some(
        crate::provider_local::cache_provider_binary("codex", &source).unwrap_or_else(|error| {
            tracing::warn!(%error, "host-local Codex binary unavailable; using the configured one");
            source
        }),
    )
}

/// Why Codex did not do what it was asked.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum CodexError {
    /// There is no program to run, or it does not start.
    NoProgram,
    /// It does not know the request.
    TooOld,
    /// It did not answer in time.
    NoAnswer,
    /// It ended, or was ended.
    Ended,
    /// Its link is not on OpenAI's sign-in host.
    ForeignLink,
    /// Its own words, cut and without control characters. For the person who
    /// asked, never for a log.
    Refused(String),
}

impl CodexError {
    /// For a log line.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NoProgram => "no_program",
            Self::TooOld => "too_old",
            Self::NoAnswer => "no_answer",
            Self::Ended => "ended",
            Self::ForeignLink => "foreign_link",
            Self::Refused(_) => "refused",
        }
    }
}

/// The Codex processes this module has running, by process group.
///
/// Every start and every kill goes through here. A group is on the list from
/// its start until just before its leader is reaped, so a group id is never
/// signalled after the system could have given it to someone else.
#[derive(Default)]
pub(super) struct Processes(Mutex<Groups>);

#[derive(Default)]
struct Groups {
    running: HashSet<i32>,
    /// While this is not zero nothing starts.
    holds: usize,
}

impl Groups {
    /// Signal a group and take it off the list. Only with the list in hand: its
    /// leader is reaped after it has left the list, so until then the id is its.
    fn end(&mut self, pid: i32) {
        if self.running.remove(&pid) {
            kill_group(pid);
        }
    }
}

/// Nothing starts while this exists.
pub(super) struct Hold(Arc<Processes>);

impl Drop for Hold {
    fn drop(&mut self) {
        self.0.groups().holds -= 1;
    }
}

impl Processes {
    fn groups(&self) -> MutexGuard<'_, Groups> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    async fn start(self: &Arc<Self>, command: &mut Command) -> Result<(Child, Group), CodexError> {
        command.process_group(0);
        let mut attempt = 0;
        loop {
            match self.try_start(command) {
                // A program that was just installed can be "busy" for a moment,
                // while another thread's fork still holds it open.
                Err(ErrorKind::ExecutableFileBusy) if attempt < 10 => {
                    attempt += 1;
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                Err(ErrorKind::Interrupted) => return Err(CodexError::Ended),
                Err(kind) => {
                    tracing::warn!(%kind, "could not start Codex");
                    return Err(CodexError::NoProgram);
                }
                Ok(started) => return Ok(started),
            }
        }
    }

    /// `Interrupted` while there is a [`Hold`].
    fn try_start(self: &Arc<Self>, command: &mut Command) -> Result<(Child, Group), ErrorKind> {
        // Started under the lock, so that `end_all` cannot miss one.
        let mut groups = self.groups();
        if groups.holds > 0 {
            return Err(ErrorKind::Interrupted);
        }
        let child = command.spawn().map_err(|error| error.kind())?;
        let pid = child.id().ok_or(ErrorKind::Other)? as i32;
        groups.running.insert(pid);
        let processes = self.clone();
        Ok((child, Group { processes, pid }))
    }

    fn end(&self, pid: i32) {
        self.groups().end(pid);
    }

    pub fn is_empty(&self) -> bool {
        self.groups().running.is_empty()
    }

    pub fn on_hold(&self) -> bool {
        self.groups().holds > 0
    }

    /// Let nothing start until the hold is dropped.
    pub fn hold(self: &Arc<Self>) -> Hold {
        self.groups().holds += 1;
        Hold(self.clone())
    }

    /// End every process now, without waiting for it to finish what it does.
    /// Take a [`Hold`] first.
    pub fn end_all(&self) {
        let ended = {
            let mut groups = self.groups();
            let running = groups.running.clone();
            for pid in &running {
                groups.end(*pid);
            }
            running
        };
        // Reap them here: after an `exec` nobody else would.
        let deadline = Instant::now() + Duration::from_secs(2);
        for pid in ended {
            let mut status = 0;
            // SAFETY: a child of this process; one that is reaped already
            // answers with an error.
            while unsafe { libc::waitpid(pid, &mut status, libc::WNOHANG) } == 0
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

fn kill_group(pid: i32) {
    #[cfg(test)]
    tests::ON_SIGNAL.with_borrow(|look| look.iter().for_each(|look| look()));
    // SAFETY: signals only the group this module started.
    unsafe { libc::kill(-pid, libc::SIGKILL) };
}

/// One process group. Dropping it ends the whole group, so a task that is
/// cancelled at any point leaves nothing behind.
struct Group {
    processes: Arc<Processes>,
    pid: i32,
}

impl Drop for Group {
    fn drop(&mut self) {
        self.processes.end(self.pid);
    }
}

/// Whether the child has exited, without reaping it: until then its id, and so
/// its group's, belongs to it.
fn has_exited(pid: i32) -> bool {
    let mut info = std::mem::MaybeUninit::<libc::siginfo_t>::zeroed();
    // SAFETY: a zeroed siginfo_t is valid, and stays zeroed when the child is
    // still running.
    let (answer, info) = unsafe {
        let answer = libc::waitid(
            libc::P_PID,
            pid as libc::id_t,
            info.as_mut_ptr(),
            libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
        );
        (answer, info.assume_init())
    };
    answer != 0 || info.si_signo != 0
}

/// Wait up to `limit` for the process to end by itself, then end its group and
/// reap it.
async fn finish(mut child: Child, group: Group, limit: Duration) {
    let deadline = Instant::now() + limit;
    while !has_exited(group.pid) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    // Also after an orderly end: what it started may still run.
    drop(group);
    let _ = child.wait().await;
}

/// What a sign-in shows to the person who asked for it. No `Debug`.
pub(super) struct DeviceSignIn {
    pub login_id: String,
    pub verification_url: String,
    pub user_code: String,
}

pub(super) struct AppServer {
    // Declared first so that it is dropped first: the group is ended while its
    // leader is not reaped yet.
    group: Group,
    child: Child,
    stdin: ChildStdin,
    stdout: Lines<BufReader<ChildStdout>>,
    next_id: u64,
    finished: VecDeque<Value>,
}

impl AppServer {
    /// Start Codex on an instance and introduce ourselves. The caller limits
    /// the time; dropping the future ends the process.
    pub async fn start(
        processes: &Arc<Processes>,
        program: &Path,
        paths: &CodexInstancePaths,
    ) -> Result<Self, CodexError> {
        let mut command = Command::new(program);
        command
            .arg("app-server")
            .envs(instance_env(paths))
            // Not the daemon's directory, which may have a project's settings.
            .current_dir(&paths.home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (mut child, group) = processes.start(&mut command).await?;
        let stdin = child.stdin.take().ok_or(CodexError::Ended)?;
        let stdout = child.stdout.take().ok_or(CodexError::Ended)?;
        let mut server = Self {
            group,
            child,
            stdin,
            stdout: BufReader::new(stdout).lines(),
            next_id: 1,
            finished: VecDeque::new(),
        };
        // The name only labels this private process.
        server
            .call(
                "initialize",
                Some(json!({
                    "clientInfo": {
                        "name": "apas",
                        "title": "APAS",
                        "version": env!("APAS_VERSION"),
                    }
                })),
            )
            .await?;
        server.send(&json!({"method": "initialized"})).await?;
        Ok(server)
    }

    /// Ask for a one-time code.
    pub async fn start_sign_in(&mut self) -> Result<DeviceSignIn, CodexError> {
        let answer = self
            .call(
                "account/login/start",
                Some(json!({"type": "chatgptDeviceCode"})),
            )
            .await?;
        let text = |key: &str| answer.get(key).and_then(Value::as_str).map(str::to_string);
        let (Some(login_id), Some(verification_url), Some(user_code)) =
            (text("loginId"), text("verificationUrl"), text("userCode"))
        else {
            return Err(CodexError::TooOld);
        };
        // Whatever Codex or something in its place says, the person is sent
        // to OpenAI and nowhere else.
        let shown_as_it_is =
            |text: &str| text.len() <= 500 && text.bytes().all(|byte| byte.is_ascii_graphic());
        if !verification_url.starts_with(CODEX_VERIFICATION_URL_PREFIX)
            || !shown_as_it_is(&verification_url)
            || !shown_as_it_is(&user_code)
        {
            return Err(CodexError::ForeignLink);
        }
        Ok(DeviceSignIn {
            login_id,
            verification_url,
            user_code,
        })
    }

    /// Wait for the sign-in to end. It has no time limit of its own. Dropping
    /// the future loses nothing.
    pub async fn sign_in_finished(&mut self, login_id: &str) -> Result<(), CodexError> {
        loop {
            while let Some(end) = self.finished.pop_front() {
                let other = end
                    .get("loginId")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id != login_id);
                if other {
                    continue;
                }
                if end.get("success").and_then(Value::as_bool) == Some(true) {
                    return Ok(());
                }
                let reason = end.get("error").and_then(Value::as_str).unwrap_or_default();
                return Err(CodexError::Refused(clean(reason)));
            }
            let message = self.receive().await?;
            self.note(message);
        }
    }

    pub async fn cancel_sign_in(&mut self, login_id: &str) -> Result<(), CodexError> {
        self.call("account/login/cancel", Some(json!({"loginId": login_id})))
            .await
            .map(drop)
    }

    /// The ChatGPT account of the stored login. `None` for another kind of
    /// login, such as an API key. That Codex sees no login at all is an error:
    /// it says nothing about the one that is there.
    pub async fn account(&mut self) -> Result<Option<CodexAccountLabel>, CodexError> {
        let answer = self.read_account().await?;
        let account = &answer["account"];
        if !account.is_object() {
            return Err(CodexError::Refused(String::new()));
        }
        if account.get("type").and_then(Value::as_str) != Some("chatgpt") {
            return Ok(None);
        }
        let text = |key: &str| {
            account
                .get(key)
                .and_then(Value::as_str)
                .map(clean)
                .filter(|text| !text.is_empty())
        };
        Ok(Some(CodexAccountLabel {
            email: text("email"),
            plan: text("planType").filter(|plan| plan != "unknown"),
        }))
    }

    /// Whether Codex says that nobody is signed in. It says the same of a login
    /// file that is empty or that it cannot read, so this proves something only
    /// when there is no file. With a model provider that needs no OpenAI login
    /// it proves nothing.
    pub async fn nobody_is_signed_in(&mut self) -> Result<bool, CodexError> {
        let answer = self.read_account().await?;
        let nobody = answer.get("account").is_some_and(Value::is_null);
        Ok(nobody && answer["requiresOpenaiAuth"] == json!(true))
    }

    async fn read_account(&mut self) -> Result<Value, CodexError> {
        self.call("account/read", Some(json!({"refreshToken": false})))
            .await
    }

    /// Remove the stored login. Codex also asks OpenAI to revoke its tokens,
    /// and does not say when that fails.
    pub async fn log_out(&mut self) -> Result<(), CodexError> {
        self.call("account/logout", None).await.map(drop)
    }

    /// Close its input, which ends it, and end what is left after `limit`.
    pub async fn close(self, limit: Duration) {
        let Self {
            group,
            child,
            stdin,
            stdout,
            ..
        } = self;
        drop(stdin);
        drop(stdout);
        finish(child, group, limit).await;
    }

    async fn send(&mut self, message: &Value) -> Result<(), CodexError> {
        let mut line = message.to_string();
        line.push('\n');
        let sent = async {
            self.stdin.write_all(line.as_bytes()).await?;
            self.stdin.flush().await
        };
        sent.await.map_err(|_| CodexError::Ended)
    }

    async fn receive(&mut self) -> Result<Value, CodexError> {
        // Something that Codex started can hold its output open after it, so
        // the end of the output alone does not tell.
        let mut exited = false;
        loop {
            match tokio::time::timeout(EXIT_CHECK, self.stdout.next_line()).await {
                Ok(Ok(Some(line))) => {
                    // Anything else on the output is not a message.
                    if let Ok(message @ Value::Object(_)) = serde_json::from_str(&line) {
                        return Ok(message);
                    }
                }
                Ok(Ok(None) | Err(_)) => return Err(CodexError::Ended),
                Err(_) if exited => return Err(CodexError::Ended),
                Err(_) => exited = has_exited(self.group.pid),
            }
        }
    }

    async fn call(&mut self, method: &str, params: Option<Value>) -> Result<Value, CodexError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut request = json!({"id": id, "method": method});
        if let Some(params) = params {
            request["params"] = params;
        }
        self.send(&request).await?;
        loop {
            let mut message = self.receive().await?;
            if message.get("method").is_some() {
                self.note(message);
            } else if message.get("id").and_then(Value::as_u64) == Some(id) {
                return match message.get("error") {
                    Some(error) => Err(refusal(error)),
                    None => Ok(message["result"].take()),
                };
            }
        }
    }

    /// Keep the end of a sign-in, which can overtake an answer. Nothing else
    /// that Codex reports by itself matters here.
    fn note(&mut self, mut message: Value) {
        if message["method"] == "account/login/completed" {
            self.finished.push_back(message["params"].take());
        }
    }
}

/// Codex answers a request it does not know with "method not found", or with
/// the parser's complaint about an unknown variant.
fn refusal(error: &Value) -> CodexError {
    let text = error.get("message").and_then(Value::as_str).unwrap_or("");
    if error.get("code").and_then(Value::as_i64) == Some(-32601) || text.contains("unknown variant")
    {
        return CodexError::TooOld;
    }
    CodexError::Refused(clean(text))
}

fn clean(text: &str) -> String {
    text.chars()
        .filter(|character| !character.is_control())
        .take(TEXT_MAX_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Whether someone turned Codex's background server on in this home, or it
/// left its socket behind.
pub(super) fn has_background_server(home: &Path) -> bool {
    std::fs::symlink_metadata(home.join("app-server-control/app-server-control.sock")).is_ok()
}

/// End the background server of this home. It holds the login in memory and
/// could write it back after a sign-out.
pub(super) async fn stop_background_server(
    processes: &Arc<Processes>,
    program: &Path,
    paths: &CodexInstancePaths,
    limit: Duration,
) -> Result<(), CodexError> {
    let mut command = Command::new(program);
    command
        .args(["app-server", "daemon", "stop"])
        .envs(instance_env(paths))
        .current_dir(&paths.home)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let (child, group) = processes.start(&mut command).await?;
    finish(child, group, limit).await;
    if has_background_server(&paths.home) {
        return Err(CodexError::NoAnswer);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt as _;

    use super::*;

    thread_local! {
        /// Called just before this thread signals a group.
        pub(super) static ON_SIGNAL: std::cell::RefCell<Option<Box<dyn Fn()>>> =
            const { std::cell::RefCell::new(None) };
    }

    /// Without the list in hand another task could reap the leader first, and
    /// the system give its id to somebody else's process.
    #[tokio::test]
    async fn a_group_is_signalled_while_nobody_can_reap_its_leader() {
        let processes = Arc::new(Processes::default());
        let signals = std::rc::Rc::new(std::cell::Cell::new(0));
        let (seen, looked_at) = (signals.clone(), processes.clone());
        ON_SIGNAL.set(Some(Box::new(move || {
            assert!(looked_at.0.try_lock().is_err(), "the list is free");
            seen.set(seen.get() + 1);
        })));
        let start = || async {
            let mut command = Command::new("sleep");
            processes.start(command.arg("600")).await.ok().unwrap()
        };
        let (mut one, _group) = start().await;
        let (mut two, _other_group) = start().await;
        processes.end_all();
        assert_eq!(signals.get(), 2);
        assert!(processes.is_empty());
        // One at a time, and never twice.
        let (mut three, group) = start().await;
        drop(group);
        processes.end_all();
        assert_eq!(signals.get(), 3);
        for child in [&mut one, &mut two, &mut three] {
            let _ = child.wait().await;
        }
        ON_SIGNAL.set(None);
    }

    #[test]
    fn a_configured_program_is_used_only_when_it_can_run() {
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("my-codex");
        let configured = program.to_str().unwrap();
        assert_eq!(program_at(configured), None);
        // A script runs from where it is; only a native program is copied.
        std::fs::write(&program, "#!/bin/sh\nexit 0 # no native program\n").unwrap();
        assert_eq!(program_at(configured), None, "not executable");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(program_at(configured), Some(program.clone()));
    }

    #[test]
    fn text_from_codex_is_cut_and_has_no_control_characters() {
        assert_eq!(
            clean(" denied\u{1b}[31m\r\nby policy\u{7} "),
            "denied[31mby policy"
        );
        assert_eq!(clean(&"é".repeat(500)).chars().count(), 200);
    }

    #[test]
    fn an_unknown_request_means_codex_is_too_old() {
        for error in [
            json!({"code": -32601, "message": "Method not found"}),
            json!({"code": -32600, "message": "Invalid request: unknown variant `account/login/start`, expected one of `initialize`"}),
            json!({"code": -32600, "message": "Invalid request: unknown variant `chatgptDeviceCode`"}),
        ] {
            assert!(refusal(&error) == CodexError::TooOld, "{error}");
        }
        assert!(
            refusal(&json!({"code": -32600, "message": "ChatGPT login is disabled."}))
                == CodexError::Refused("ChatGPT login is disabled.".into())
        );
    }
}
