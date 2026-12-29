//! A daemon, or a pane host, that is started with the environment of a tab on
//! a Codex instance does not run anything on that instance's login.
//!
//! These start the real program, because it is `main` that has to see to it.
//! Everything they start has directories of its own and ends with the test.

#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use uuid::Uuid;

const APAS: &str = env!("CARGO_BIN_EXE_apas");

/// Directories of a user of their own.
struct Home(tempfile::TempDir);

impl Home {
    fn new() -> Self {
        let home = Self(tempfile::tempdir().unwrap());
        for name in ["home", "config", "run", "tmux"] {
            home.private_dir(&home.path(name));
        }
        home
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn private_dir(&self, path: &Path) {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(path)
            .unwrap();
    }

    /// A program that writes down its environment, and then waits.
    fn tell_tale(&self) -> PathBuf {
        let program = self.path("tell-tale");
        let told = self.path("environment").display().to_string();
        let script =
            format!("#!/bin/sh\nenv > '{told}.new'\nmv '{told}.new' '{told}'\nexec sleep 60\n");
        fs::write(&program, script).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        program
    }

    fn told(&self) -> HashMap<String, String> {
        let told = self.path("environment");
        eventually("the program to run", || told.exists());
        let told = fs::read_to_string(told).unwrap();
        told.lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    /// `program` with nothing of the environment of whoever runs the tests.
    fn command(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let mut command = Command::new(program);
        command
            .env_clear()
            .env("PATH", "/usr/local/bin:/usr/bin:/bin")
            .env("LANG", "C.UTF-8")
            .env("HOME", self.path("home"))
            .env("APAS_CONFIG_DIR", self.path("config"))
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env("TMUX_TMPDIR", self.path("tmux"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        command
    }

    /// As a program started in a tab on an instance.
    fn command_in_an_instance_tab(&self, program: impl AsRef<std::ffi::OsStr>) -> Command {
        let instance = self.path("config").join("codex/0123456789ab");
        let mut command = self.command(program);
        command
            .env("CODEX_HOME", instance.join("home"))
            .env("CODEX_SQLITE_HOME", instance.join("sqlite"))
            .env("CODEX_ACCESS_TOKEN", "")
            .env("CODEX_API_KEY", "")
            .env("OPENAI_API_KEY", "the-owner's");
        command
    }
}

fn eventually(what: &str, mut is_so: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !is_so() {
        assert!(Instant::now() < deadline, "waited too long for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A process with all that it started.
struct Group(Child);

impl Group {
    fn start(mut command: Command) -> Self {
        Self(command.process_group(0).spawn().unwrap())
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        // SAFETY: the group that `start` made. Its leader is not reaped yet.
        unsafe { libc::kill(-(self.0.id() as i32), libc::SIGKILL) };
        let _ = self.0.wait();
    }
}

/// What the daemon gives to what it starts. The first of it is the person's
/// shell, which it asks for its PATH.
fn environment_of_a_daemon(home: &Home, mut command: Command) -> HashMap<String, String> {
    command.env("SHELL", home.tell_tale()).args([
        "--server",
        "ws://127.0.0.1:9",
        "--token",
        "none",
        "daemon",
    ]);
    let _daemon = Group::start(command);
    home.told()
}

fn codex_names(environment: &HashMap<String, String>) -> Vec<&str> {
    let mut names: Vec<_> = environment
        .keys()
        .map(String::as_str)
        .filter(|name| name.starts_with("CODEX_"))
        .collect();
    names.sort_unstable();
    names
}

#[test]
fn a_daemon_started_in_an_instance_tab_is_not_on_that_login() {
    let home = Home::new();
    let command = home.command_in_an_instance_tab(APAS);
    let environment = environment_of_a_daemon(&home, command);
    assert_eq!(codex_names(&environment), [""; 0]);
    assert_eq!(environment["OPENAI_API_KEY"], "the-owner's");
}

#[test]
fn a_daemon_keeps_a_codex_home_that_its_owner_set() {
    let home = Home::new();
    let own = home.path("home/my-codex");
    let mut command = home.command(APAS);
    command
        .env("CODEX_HOME", &own)
        .env("CODEX_ACCESS_TOKEN", "the-owner's");
    let environment = environment_of_a_daemon(&home, command);
    assert_eq!(
        codex_names(&environment),
        ["CODEX_ACCESS_TOKEN", "CODEX_HOME"]
    );
    assert_eq!(environment["CODEX_HOME"], own.to_str().unwrap());
    assert_eq!(environment["CODEX_ACCESS_TOKEN"], "the-owner's");
}

/// A tmux server for this test alone.
struct Tmux<'a> {
    home: &'a Home,
    socket: String,
}

impl Tmux<'_> {
    fn run(&self, mut command: Command, args: &[&str]) {
        let done = command.args(["-L", &self.socket]).args(args).status();
        assert!(done.unwrap().success(), "tmux {args:?}");
    }
}

impl Drop for Tmux<'_> {
    fn drop(&mut self) {
        let _ = self
            .home
            .command("tmux")
            .args(["-L", &self.socket, "kill-server"])
            .status();
    }
}

/// A project's tmux server outlives the daemon that started it, and gives
/// each new pane host the environment that it got from that one.
#[test]
fn a_pane_host_does_not_take_an_instance_from_its_tmux_server() {
    if Command::new("tmux").arg("-V").output().is_err() {
        eprintln!("skipped: there is no tmux here");
        return;
    }
    let home = Home::new();
    let project = Uuid::new_v4();
    let tmux = Tmux {
        home: &home,
        socket: format!("apas-{project}"),
    };
    tmux.run(
        home.command_in_an_instance_tab("tmux"),
        &["new-session", "-d", "-s", "earlier", "sleep 60"],
    );

    // What `pane_host::launch_host` prepares for a tab on the Default login.
    let runtime = home.path("run").join("host");
    home.private_dir(&runtime);
    let private_file = |name: &str, contents: &str| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(runtime.join(name))
            .unwrap();
        file.write_all(contents.as_bytes()).unwrap();
        runtime.join(name)
    };
    let credential = private_file("credential", "of this test");
    let socket = runtime.join("c.sock");
    let runtime_id = Uuid::new_v4();
    let descriptor = serde_json::json!({
        "protocol_version": 1,
        "project_id": project,
        "pane_id": 7,
        "runtime_id": runtime_id,
        "instance_id": Uuid::new_v4(),
        "owner_uid": unsafe { libc::getuid() },
        "controller_generation": 1,
        "session_name": "host",
        "socket_path": socket,
        "credential_path": credential,
        "created_at_unix_ms": 0,
    });
    private_file("runtime.json", &descriptor.to_string());
    let runtime = runtime.to_str().unwrap();
    // The daemon that asks for it is in order.
    tmux.run(
        home.command("tmux"),
        &[
            "new-session",
            "-d",
            "-s",
            "host",
            APAS,
            "pane-host",
            "--runtime-dir",
            runtime,
        ],
    );

    let mut controller = None;
    eventually("the pane host", || {
        controller = UnixStream::connect(&socket).ok();
        controller.is_some()
    });
    let mut controller = controller.unwrap();
    let create = serde_json::json!({
        "type": "create",
        "protocol_version": 1,
        "credential": "of this test",
        "project_id": project,
        "pane_id": 7,
        "runtime_id": runtime_id,
        "controller_id": Uuid::new_v4(),
        "controller_generation": 1,
        "provider": "codex",
        "binary_path": home.tell_tale(),
        "cwd": home.path("home"),
        "env": [["CODEX_SQLITE_HOME", "/var/tmp/of-the-default-login"]],
        "conversation_id": Uuid::new_v4(),
        "resume": false,
        "initial_prompt": null,
    });
    let create = create.to_string();
    controller
        .write_all(&(create.len() as u32).to_be_bytes())
        .unwrap();
    controller.write_all(create.as_bytes()).unwrap();
    // Say why when it refuses.
    controller
        .set_read_timeout(Some(Duration::from_secs(60)))
        .unwrap();
    let mut length = [0; 4];
    controller.read_exact(&mut length).unwrap();
    let mut answer = vec![0; u32::from_be_bytes(length) as usize];
    controller.read_exact(&mut answer).unwrap();
    let answer = String::from_utf8(answer).unwrap();
    assert!(answer.contains("adopted"), "{answer}");

    let environment = home.told();
    assert_eq!(codex_names(&environment), ["CODEX_SQLITE_HOME"]);
    assert_eq!(
        environment["CODEX_SQLITE_HOME"],
        "/var/tmp/of-the-default-login"
    );
    // It came through that server.
    assert_eq!(environment["OPENAI_API_KEY"], "the-owner's");
}
