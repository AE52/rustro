#![cfg(unix)]
//! The server with real repositories, terminals and programs.

use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use rustro_core::client::{Client, Incoming};
use rustro_core::proto::*;
use rustro_core::screen::{Screen, Size};
use rustro_core::server::{Access, Hub};

struct Setup {
    dir: tempfile::TempDir,
    hub: Arc<Hub>,
    repo: String,
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=T", "-c", "user.email=t@example.com", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path().join("a repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("file.txt"), "one\n").unwrap();
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-qm", "first"]);
    let hub = Hub::new(&dir.path().join("home"), || {}).unwrap().with_worktrees(dir.path().join("trees"));
    let repo = repo.canonicalize().unwrap().to_string_lossy().into_owned();
    Setup { dir, hub, repo }
}

fn join(s: &Setup, access: Access) -> (Client, Receiver<Incoming>) {
    let (ours, theirs) = UnixStream::pair().unwrap();
    let hub = s.hub.clone();
    std::thread::spawn(move || {
        let to = theirs.try_clone().unwrap();
        hub.connect(&theirs, to, access);
        let _ = theirs.shutdown(std::net::Shutdown::Both);
    });
    Client::new(ours.try_clone().unwrap(), ours).unwrap()
}

fn shell(c: &Client, cwd: &str) -> u32 {
    match c.call(Request::Start { cwd: cwd.into(), agent: "shell".into(), prompt: None, cols: 80, rows: 24 }).unwrap() {
        Reply::Session(s) => s.id,
        other => panic!("{other:?}"),
    }
}

/// Follows a session until its screen shows the text.
fn until(incoming: &Receiver<Incoming>, screen: &mut Screen, id: u32, text: &str) {
    let end = Instant::now() + Duration::from_secs(20);
    while !screen.text().contains(text) {
        match incoming.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok(Incoming::Output(of, data)) if of == id => drop(screen.feed(&data)),
            Ok(Incoming::Screen(of, size, data)) if of == id => {
                *screen = Screen::new(size);
                screen.feed(&data);
            }
            Ok(_) => {}
            Err(e) => panic!("{e}: {text:?} did not come:\n{}", screen.text()),
        }
    }
}

fn until_ended(incoming: &Receiver<Incoming>, id: u32) -> SessionInfo {
    let end = Instant::now() + Duration::from_secs(20);
    loop {
        match incoming.recv_timeout(end.saturating_duration_since(Instant::now())).expect("the session ends") {
            Incoming::Event(Event::Session(s)) if s.id == id && s.status == Status::Ended => return s,
            _ => {}
        }
    }
}

#[test]
fn worktrees_are_made_looked_at_and_removed() {
    let s = setup();
    let (c, _in) = join(&s, Access::Owner);
    let Reply::Project(p) = c.call(Request::AddProject { path: s.repo.clone() }).unwrap() else { panic!() };
    assert_eq!((p.name.as_str(), p.worktrees.len(), p.worktrees[0].main), ("a repo", 1, true));
    let new =
        |name: &str, base: Option<&str>| c.call(Request::CreateWorktree { project: p.id.clone(), name: name.into(), base: base.map(Into::into) });
    let Reply::Worktree(w) = new("Fix: ../the bug", None).unwrap() else { panic!() };
    assert_eq!(w.branch.as_deref(), Some("Fix-.-the-bug"));
    assert!(Path::new(&w.path).starts_with(s.dir.path().canonicalize().unwrap().join("trees")));
    assert!(new("Fix: ../the bug", None).is_err(), "it is there already");
    assert!(new("x", Some("--output=/tmp/x")).is_err() && new("..", None).is_err() && new("", None).is_err());

    std::fs::write(Path::new(&w.path).join("file.txt"), "two\n").unwrap();
    std::fs::write(Path::new(&w.path).join("yeni dosya ğ.txt"), "new\n").unwrap();
    let Reply::Changes(changes) = c.call(Request::Changes { path: w.path.clone() }).unwrap() else { panic!() };
    assert_eq!(changes, [Change { path: "file.txt".into(), state: " M".into() }, Change { path: "yeni dosya ğ.txt".into(), state: "??".into() }]);
    let diff = |file: &str| c.call(Request::Diff { path: w.path.clone(), file: file.into() });
    assert!(matches!(diff("file.txt").unwrap(), Reply::Text(t) if t.contains("-one\n+two")));
    assert!(matches!(diff("yeni dosya ğ.txt").unwrap(), Reply::Text(t) if t.contains("+new")));
    assert!(diff("/etc/passwd").is_err() && diff("../../home/projects.json").is_err());

    let remove = |path: &str, force| c.call(Request::RemoveWorktree { project: p.id.clone(), path: path.into(), force });
    assert!(remove(&w.path, false).is_err(), "there are changes");
    assert!(remove(&s.repo, true).is_err() && Path::new(&s.repo).exists(), "the project's own folder stays");
    assert!(remove(&s.dir.path().to_string_lossy(), true).is_err());
    let id = shell(&c, &w.path);
    assert!(remove(&w.path, true).is_err(), "a session runs there");
    c.call(Request::Stop { session: id }).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    while remove(&w.path, true).is_err() {
        assert!(Instant::now() < end);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(!Path::new(&w.path).exists());
}

#[test]
fn a_session_lives_on_without_clients_and_comes_back_whole() {
    let s = setup();
    let (c, incoming) = join(&s, Access::Owner);
    c.call(Request::AddProject { path: s.repo.clone() }).unwrap();
    c.call(Request::Watch).unwrap();
    let id = shell(&c, &s.repo);
    let mut screen = Screen::new(Size::new(80, 24));
    c.call(Request::Attach { session: id, cols: 80, rows: 24 }).unwrap();
    c.typed(id, b"echo sum-$((40+2)) in $(basename \"$PWD\")\r").unwrap();
    until(&incoming, &mut screen, id, "sum-42 in a repo");
    c.typed(id, b"(sleep 0.5; echo later-$((1+1))) &\r").unwrap();
    std::thread::sleep(Duration::from_millis(100));
    drop((c, incoming));
    std::thread::sleep(Duration::from_millis(900));

    let (c, incoming) = join(&s, Access::Owner);
    c.call(Request::Watch).unwrap();
    let mut screen = Screen::new(Size::new(100, 30));
    c.call(Request::Attach { session: id, cols: 100, rows: 30 }).unwrap();
    until(&incoming, &mut screen, id, "later-2");
    assert!(screen.text().contains("sum-42 in a repo"));
    c.typed(id, b"stty size; exit 7\r").unwrap();
    until(&incoming, &mut screen, id, "30 100");
    assert_eq!(until_ended(&incoming, id).exit_code, Some(7));
    c.call(Request::Close { session: id }).unwrap();
    assert!(c.call(Request::Attach { session: id, cols: 80, rows: 24 }).is_err());
}

#[test]
fn stopping_ends_what_ignores_it_too() {
    let s = setup();
    let (c, incoming) = join(&s, Access::Owner);
    c.call(Request::AddProject { path: s.repo.clone() }).unwrap();
    c.call(Request::Watch).unwrap();
    let id = shell(&c, &s.repo);
    let mut screen = Screen::new(Size::new(80, 24));
    c.call(Request::Attach { session: id, cols: 80, rows: 24 }).unwrap();
    c.typed(id, b"exec sh -c 'trap \"\" HUP TERM; echo re''ady; while :; do sleep 0.2; done'\r").unwrap();
    until(&incoming, &mut screen, id, "ready");
    c.call(Request::Stop { session: id }).unwrap();
    until_ended(&incoming, id);
}

#[test]
fn each_level_may_only_do_its_part() {
    let s = setup();
    let (owner, incoming) = join(&s, Access::Owner);
    owner.call(Request::AddProject { path: s.repo.clone() }).unwrap();
    let id = shell(&owner, &s.repo);
    let mut screen = Screen::new(Size::new(80, 24));
    owner.call(Request::Attach { session: id, cols: 80, rows: 24 }).unwrap();

    let (look, seen) = join(&s, Access::Look);
    let start = || Request::Start { cwd: s.repo.clone(), agent: "shell".into(), prompt: None, cols: 80, rows: 24 };
    assert!(matches!(look.call(Request::Watch).unwrap(), Reply::State(st) if st.sessions.len() == 1));
    assert!(look.call(start()).is_err() && look.call(Request::Stop { session: id }).is_err() && look.call(Request::Shutdown).is_err());
    assert!(look.call(Request::Resize { session: id, cols: 10, rows: 5 }).is_err());
    look.call(Request::Attach { session: id, cols: 10, rows: 5 }).unwrap();
    look.typed(id, b"echo from-look\r").unwrap();
    look.call(Request::Watch).unwrap();

    let (talk, _in) = join(&s, Access::Talk);
    assert!(talk.call(start()).is_err());
    talk.typed(id, b"echo from-talk; stty size\r").unwrap();
    until(&incoming, &mut screen, id, "24 80");
    assert!(!screen.text().contains("from-look"));
    assert!(matches!(look.call(Request::Read { session: id }).unwrap(), Reply::Text(t) if t.contains("24 80")));
    let mut other = Screen::new(Size::new(80, 24));
    until(&seen, &mut other, id, "24 80");

    let (full, _in) = join(&s, Access::Full);
    assert!(matches!(full.call(start()).unwrap(), Reply::Session(_)));
    assert!(full.call(Request::AddProject { path: "/".into() }).is_err());
    assert!(full.call(Request::Start { cwd: "/".into(), agent: "shell".into(), prompt: None, cols: 80, rows: 24 }).is_err(), "not in a project");
    s.hub.stop_all();
}

#[test]
fn much_output_does_not_wait_for_a_client_that_does_not_read() {
    let s = setup();
    let (c, incoming) = join(&s, Access::Owner);
    c.call(Request::AddProject { path: s.repo.clone() }).unwrap();
    let id = shell(&c, &s.repo);
    let mut screen = Screen::new(Size::new(80, 24));
    c.call(Request::Attach { session: id, cols: 80, rows: 24 }).unwrap();

    // Attaches by hand and then never reads.
    let (mut stuck, theirs) = UnixStream::pair().unwrap();
    let hub = s.hub.clone();
    std::thread::spawn(move || hub.connect(&theirs.try_clone().unwrap(), theirs, Access::Look));
    write_frame(&mut stuck, &json_frame(&Call { id: 1, request: Request::Attach { session: id, cols: 80, rows: 24 } })).unwrap();

    c.typed(id, b"yes 0123456789012345678901234567890123456789 | head -n 400000; echo al''l\r").unwrap();
    until(&incoming, &mut screen, id, "\nall");
    // It reads at last: what it gets ends with the screen as it is.
    stuck.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
    let mut late = Screen::new(Size::new(80, 24));
    let mut bytes = 0;
    while !late.text().contains("\nall") {
        let (kind, body) = read_frame(&mut stuck, MAX_FRAME).unwrap().unwrap();
        bytes += body.len();
        match kind {
            DATA => drop(late.feed(split_session(&body).unwrap().1)),
            SCREEN => drop(late.feed(split_screen(split_session(&body).unwrap().1).unwrap().2)),
            _ => {}
        }
    }
    assert!(bytes < 8 << 20, "{bytes} bytes were kept for it");
    s.hub.stop_all();
}

#[test]
fn a_client_that_sends_nonsense_is_let_go() {
    let s = setup();
    for bad in [frame(JSON, &[b"{}"]), frame(b'?', &[b"x"]), vec![0xff; 5]] {
        let (mut ours, theirs) = UnixStream::pair().unwrap();
        let hub = s.hub.clone();
        let done = std::thread::spawn(move || hub.connect(&theirs.try_clone().unwrap(), theirs, Access::Look));
        write_frame(&mut ours, &bad).unwrap();
        done.join().unwrap();
    }
}

#[test]
fn every_client_is_told_the_size() {
    let s = setup();
    let (big, incoming) = join(&s, Access::Owner);
    big.call(Request::AddProject { path: s.repo.clone() }).unwrap();
    let id = shell(&big, &s.repo);
    big.call(Request::Attach { session: id, cols: 120, rows: 40 }).unwrap();
    let (phone, _seen) = join(&s, Access::Talk);
    phone.call(Request::Attach { session: id, cols: 45, rows: 30 }).unwrap();
    let end = Instant::now() + Duration::from_secs(10);
    let mut size = Size::new(80, 24);
    while size != Size::new(45, 30) {
        if let Incoming::Screen(_, now, _) = incoming.recv_timeout(end.saturating_duration_since(Instant::now())).expect("the new size comes") {
            size = now;
        }
    }
    s.hub.stop_all();
}

#[test]
fn an_agent_that_reports_is_believed() {
    let s = setup();
    let (c, incoming) = join(&s, Access::Owner);
    c.call(Request::AddProject { path: s.repo.clone() }).unwrap();
    c.call(Request::Watch).unwrap();
    let id = shell(&c, &s.repo);
    for status in [Status::Working, Status::Waiting, Status::Idle] {
        c.call(Request::Report { session: id, status, conversation: None }).unwrap();
        let end = Instant::now() + Duration::from_secs(10);
        loop {
            match incoming.recv_timeout(end.saturating_duration_since(Instant::now())).expect("the report is passed on") {
                Incoming::Event(Event::Session(i)) if i.id == id && i.status == status => break,
                _ => {}
            }
        }
    }
    let (full, _in) = join(&s, Access::Full);
    assert!(full.call(Request::Report { session: id, status: Status::Working, conversation: None }).is_err(), "only from this machine");
    s.hub.stop_all();
}

#[test]
fn sessions_are_listed_again_after_a_restart() {
    let mut s = setup();
    s.hub.restore().unwrap();
    let (c, incoming) = join(&s, Access::Owner);
    c.call(Request::AddProject { path: s.repo.clone() }).unwrap();
    let (kept, closed) = (shell(&c, &s.repo), shell(&c, &s.repo));
    c.call(Request::Rename { session: kept, name: "mine".into() }).unwrap();
    c.call(Request::Attach { session: kept, cols: 90, rows: 20 }).unwrap();
    c.typed(kept, b"echo left-$((40+2))\r").unwrap();
    until(&incoming, &mut Screen::new(Size::new(90, 20)), kept, "left-42");
    c.call(Request::Report { session: kept, status: Status::Idle, conversation: Some("--help".into()) }).unwrap();
    assert!(c.call(Request::Continue { session: kept, cols: 80, rows: 24 }).is_err(), "it still runs");
    c.call(Request::Watch).unwrap();
    c.call(Request::Stop { session: closed }).unwrap();
    until_ended(&incoming, closed);
    s.hub.stop_all();
    c.call(Request::Close { session: closed }).unwrap();

    s.hub = Hub::new(&s.dir.path().join("home"), || {}).unwrap();
    std::fs::write(s.dir.path().join("home/sessions/77.json"), "broken").unwrap();
    s.hub.restore().unwrap();
    let (c, _in) = join(&s, Access::Owner);
    let Reply::State(state) = c.call(Request::Watch).unwrap() else { panic!() };
    let [info] = &state.sessions[..] else { panic!("{:?}", state.sessions) };
    assert_eq!((info.id, info.name.as_str(), info.status, info.can_continue), (kept, "mine", Status::Ended, false));
    assert!(matches!(c.call(Request::Read { session: kept }).unwrap(), Reply::Text(t) if t.contains("left-42")));
    c.call(Request::Attach { session: kept, cols: 60, rows: 20 }).unwrap();
    assert!(c.typed(kept, b"x").is_ok() && c.call(Request::Stop { session: kept }).is_ok(), "nothing happens");
    assert!(c.call(Request::Continue { session: kept, cols: 80, rows: 24 }).is_err(), "there is no conversation");
    assert_eq!(shell(&c, &s.repo), 78, "no number is given twice");
    c.call(Request::Close { session: kept }).unwrap();
    assert!(!s.dir.path().join(format!("home/sessions/{kept}.json")).exists());
    s.hub.stop_all();
}

#[test]
fn chosen_files_are_committed_and_pushed() {
    let s = setup();
    let (c, _in) = join(&s, Access::Owner);
    let Reply::Project(p) = c.call(Request::AddProject { path: s.repo.clone() }).unwrap() else { panic!() };
    let Reply::Worktree(w) = c.call(Request::CreateWorktree { project: p.id, name: "work".into(), base: None }).unwrap() else { panic!() };
    let dir = Path::new(&w.path);
    let out = |args: &[&str]| String::from_utf8(std::process::Command::new("git").arg("-C").arg(dir).args(args).output().unwrap().stdout).unwrap();
    git(dir, &["config", "user.name", "T"]);
    git(dir, &["config", "user.email", "t@example.com"]);
    let commit = |files: &[&str], message: &str| {
        c.call(Request::Commit { path: w.path.clone(), files: files.iter().map(|f| f.to_string()).collect(), message: message.into() })
    };
    std::fs::write(dir.join("file.txt"), "two\n").unwrap();
    std::fs::write(dir.join("*"), "star\n").unwrap();
    std::fs::write(dir.join("other"), "other\n").unwrap();
    git(dir, &["add", "other"]);
    assert!(commit(&["*"], " ").is_err() && commit(&[], "x").is_err() && commit(&["nothing"], "x").is_err());
    commit(&["*"], "--amend").unwrap();
    assert_eq!(out(&["show", "--format=%s", "--name-only"]), "--amend\n\n*\n", "only the file with this name");
    assert!(out(&["status", "--porcelain"]).contains("A  other"), "what was staged stays so");
    commit(&["other"], "two").unwrap();
    git(dir, &["mv", "other", "moved"]);
    std::fs::remove_file(dir.join("*")).unwrap();
    commit(&["moved", "*"], "three").unwrap();
    assert_eq!(out(&["ls-files"]), "file.txt\nmoved\n");
    assert_eq!(out(&["status", "--porcelain"]), " M file.txt\n");

    let push = || c.call(Request::Push { path: w.path.clone() });
    assert!(push().is_err(), "there is nowhere to send it");
    let far = s.dir.path().join("far.git");
    git(s.dir.path(), &["init", "-q", "--bare", "far.git"]);
    git(dir, &["remote", "add", "origin", &far.to_string_lossy()]);
    push().unwrap();
    assert_eq!(out(&["rev-parse", "@{upstream}"]), out(&["rev-parse", "HEAD"]));
    git(dir, &["commit", "-q", "--amend", "-m", "other"]);
    assert!(push().is_err(), "nothing is overwritten");
    let (talk, _in) = join(&s, Access::Talk);
    assert!(talk.call(Request::Push { path: w.path.clone() }).is_err());
    assert!(c.call(Request::Commit { path: "/".into(), files: vec!["x".into()], message: "x".into() }).is_err());
}

#[test]
fn the_setup_of_a_repository_waits_for_approval() {
    let s = setup();
    let write = |text: &str| {
        std::fs::create_dir_all(Path::new(&s.repo).join(".rustro")).unwrap();
        std::fs::write(Path::new(&s.repo).join(".rustro/setup"), text).unwrap();
        git(Path::new(&s.repo), &["add", "."]);
        git(Path::new(&s.repo), &["commit", "-qm", "setup"]);
    };
    write("echo done > made\nfalse\necho no > not-made\n");
    let (c, incoming) = join(&s, Access::Owner);
    let Reply::Project(p) = c.call(Request::AddProject { path: s.repo.clone() }).unwrap() else { panic!() };
    let new = |name: &str| match c.call(Request::CreateWorktree { project: p.id.clone(), name: name.into(), base: None }).unwrap() {
        Reply::Worktree(w) => w.path,
        other => panic!("{other:?}"),
    };
    let asked = |path: &str| match c.call(Request::Setup { path: path.into() }).unwrap() {
        Reply::Setup(Some(s)) => s,
        other => panic!("{other:?}"),
    };
    let run = |path: &str, text: &str| c.call(Request::RunSetup { path: path.into(), text: text.into(), cols: 80, rows: 24 });
    let sessions = || match c.call(Request::Watch).unwrap() {
        Reply::State(s) => s.sessions,
        other => panic!("{other:?}"),
    };
    let one = new("one");
    let shown = asked(&one);
    assert!(!shown.approved && sessions().is_empty(), "nothing runs by itself");
    assert!(run(&one, "echo something else").is_err());
    let Reply::Session(i) = run(&one, &shown.text).unwrap() else { panic!() };
    assert_ne!(until_ended(&incoming, i.id).exit_code, Some(0), "the second command goes wrong");
    assert!(Path::new(&one).join("made").exists() && !Path::new(&one).join("not-made").exists());

    let two = new("two");
    let [_, again] = &sessions()[..] else { panic!("it runs by itself now") };
    assert_eq!((again.agent.as_str(), &again.cwd), ("setup", &two));
    write("echo changed > made\n");
    let three = new("three");
    assert!(!asked(&three).approved && sessions().len() == 2, "a changed file is asked about again");
    let (talk, _in) = join(&s, Access::Talk);
    assert!(talk.call(Request::RunSetup { path: three.clone(), text: asked(&three).text, cols: 80, rows: 24 }).is_err());
    s.hub.stop_all();
}
