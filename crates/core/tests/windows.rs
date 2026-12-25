//! The whole way on Windows: the socket, PowerShell in a terminal, and its end.
#![cfg(windows)]

use std::process::Command;
use std::time::{Duration, Instant};

use rustro_core::client::Client;
use rustro_core::proto::{Reply, Request, Status};
use rustro_core::server::{self, Hub};

fn until(what: &str, mut is: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(40);
    while !is() {
        assert!(Instant::now() < end, "{what} did not happen");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_shell_runs_and_ends() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("a repo");
    std::fs::create_dir(&repo).unwrap();
    for args in
        [&["init", "-q", "-b", "main"][..], &["-c", "user.name=T", "-c", "user.email=t@example.com", "commit", "-q", "--allow-empty", "-m", "x"]]
    {
        assert!(Command::new("git").arg("-C").arg(&repo).args(args).status().unwrap().success());
    }
    let home = dir.path().join("home");
    let hub = Hub::new(&home, || {}).unwrap().with_worktrees(dir.path().join("trees"));
    let _lock = server::listen(hub.clone(), &home).unwrap();
    assert!(server::listen(hub.clone(), &home).is_err(), "one server is enough");
    let (c, _incoming) = Client::local(&home).unwrap();
    let Reply::Project(p) = c.call(Request::AddProject { path: repo.to_string_lossy().into_owned() }).unwrap() else { panic!() };
    let Reply::Worktree(w) = c.call(Request::CreateWorktree { project: p.id, name: "job".into(), base: None }).unwrap() else { panic!() };
    let start = Request::Start { cwd: w.path.clone(), agent: "shell".into(), prompt: None, cols: 100, rows: 30 };
    let Reply::Session(s) = c.call(start).unwrap() else { panic!() };
    let shows = |text: &str| matches!(c.call(Request::Read { session: s.id }).unwrap(), Reply::Text(t) if t.contains(text));
    until("the prompt", || shows("PS "));
    c.typed(s.id, b"echo \"typed-$(40+2)\"\r").unwrap();
    until("the output", || shows("typed-42"));
    c.call(Request::Resize { session: s.id, cols: 80, rows: 20 }).unwrap();
    let status = || match c.call(Request::Watch).unwrap() {
        Reply::State(state) => state.sessions[0].status,
        other => panic!("{other:?}"),
    };
    c.typed(s.id, b"ping -n 100 127.0.0.1\r").unwrap();
    until("the ping", || shows("Pinging"));
    c.call(Request::Stop { session: s.id }).unwrap();
    until("the end", || status() == Status::Ended);
    hub.stop_all();
}
