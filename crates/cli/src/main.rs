//! `rustro`: the server, and commands for scripts and agents.

use std::io::Read;
use std::process::ExitCode;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use rustro_core::client::{Client, Incoming};
use rustro_core::proto::{Event, Remote, Reply, Request, Status};
use rustro_core::server::{self, Access, Hub};
use rustro_core::{Result, agents, err, paths};

const HELP: &str = "\
rustro server                               run the server (the app starts it by itself)
rustro list                                 projects, worktrees and sessions
rustro project add <folder>
rustro project remove <project>             only forgets it
rustro worktree new <project> <name> [base]
rustro worktree remove <project> <folder> [--force]
rustro start <folder> <agent> [message]     agent: claude, codex, gemini, opencode, aider, shell
rustro send <session> <text>                types the text and Enter
rustro wait <session> [seconds]             until it does not work any more
rustro show <session>                       the text on its screen
rustro continue <session>                   go on with the conversation of an ended one
rustro stop <session>
rustro changes <folder>
rustro setup <folder>                       what the repository wants to run in a new worktree
rustro remote                               whether other devices can connect
rustro remote on [port] [host ...]          lets them, through your tunnel or VPN; listens on this machine only
rustro remote off
rustro remote code [look|talk|full]         a code that lets one device in, once
rustro remote devices
rustro remote remove <device>
rustro shutdown                             ends all sessions and the server

Add --json for output that programs read.";

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let json = args.iter().position(|a| a == "--json").map(|i| args.remove(i)).is_some();
    match run(&args.iter().map(String::as_str).collect::<Vec<_>>(), json) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("rustro: {e}");
            ExitCode::FAILURE
        }
    }
}

fn connect() -> Result<(Client, Receiver<Incoming>)> {
    Client::local(&paths::home()).or_else(|e| err(format!("the server cannot be reached ({e}); start it with: rustro server")))
}

fn number(text: &str) -> Result<u32> {
    text.parse().or_else(|_| err(format!("{text} is not the number of a session")))
}

fn run(args: &[&str], json: bool) -> Result<()> {
    let ask = |request| connect().and_then(|(c, _)| c.call(request));
    let reply = match args {
        ["server"] => return serve(),
        ["hook"] => {
            // An agent must never be held up or disturbed by this.
            let _ = report();
            return Ok(());
        }
        ["list"] => ask(Request::Watch)?,
        ["project", "add", path] => {
            let path = std::path::absolute(path)?.to_string_lossy().into_owned();
            ask(Request::AddProject { path })?
        }
        ["project", "remove", project] => ask(Request::RemoveProject { project: (*project).into() })?,
        ["worktree", "new", project, name, base @ ..] if base.len() < 2 => {
            ask(Request::CreateWorktree { project: (*project).into(), name: (*name).into(), base: base.first().map(|b| b.to_string()) })?
        }
        ["worktree", "remove", project, path, force @ ..] if matches!(force, [] | ["--force"]) => {
            ask(Request::RemoveWorktree { project: (*project).into(), path: (*path).into(), force: !force.is_empty() })?
        }
        ["start", cwd, agent, prompt @ ..] => {
            let cwd = std::fs::canonicalize(cwd)?.to_string_lossy().into_owned();
            let prompt = (!prompt.is_empty()).then(|| prompt.join(" "));
            ask(Request::Start { cwd, agent: (*agent).into(), prompt, cols: 120, rows: 40 })?
        }
        ["send", session, text @ ..] if !text.is_empty() => {
            let (client, _) = connect()?;
            let id = number(session)?;
            client.typed(id, text.join(" ").as_bytes())?;
            // Agents take what comes in one piece for something pasted, Enter included.
            std::thread::sleep(Duration::from_millis(60));
            client.typed(id, b"\r")?;
            // The reply to this comes after the server has read what was typed.
            client.call(Request::Hello { version: rustro_core::proto::VERSION })?
        }
        ["wait", session, seconds @ ..] if seconds.len() < 2 => {
            let seconds = seconds.first().map_or(Ok(600), |s| s.parse().or_else(|_| err("the seconds are not a number")))?;
            return wait(number(session)?, Duration::from_secs(seconds));
        }
        ["show", session] => ask(Request::Read { session: number(session)? })?,
        ["continue", session] => ask(Request::Continue { session: number(session)?, cols: 120, rows: 40 })?,
        ["stop", session] => ask(Request::Stop { session: number(session)? })?,
        ["setup", path] => ask(Request::Setup { path: std::fs::canonicalize(path)?.to_string_lossy().into_owned() })?,
        ["changes", path] => ask(Request::Changes { path: std::fs::canonicalize(path)?.to_string_lossy().into_owned() })?,
        ["remote"] => ask(Request::GetRemote)?,
        ["remote", "off"] => ask(Request::SetRemote { remote: None })?,
        ["remote", "on", rest @ ..] => {
            let port = rest.first().map_or(Ok(7420), |p| p.parse().or_else(|_| err(format!("{p} is not a port"))))?;
            let hosts = rest.iter().skip(1).map(|h| h.to_string()).collect();
            ask(Request::SetRemote { remote: Some(Remote { port, hosts }) })?
        }
        ["remote", "code", access @ ..] if access.len() < 2 => {
            let access = match access.first().copied().unwrap_or("talk") {
                "look" => Access::Look,
                "talk" => Access::Talk,
                "full" => Access::Full,
                other => return err(format!("{other} is not look, talk or full")),
            };
            ask(Request::NewCode { access })?
        }
        ["remote", "devices"] => ask(Request::Devices)?,
        ["remote", "remove", device] => {
            ask(Request::RemoveDevice { device: device.parse().or_else(|_| err(format!("{device} is not the number of a device")))? })?
        }
        ["shutdown"] => ask(Request::Shutdown)?,
        [] | ["help" | "--help" | "-h"] => {
            println!("{HELP}");
            return Ok(());
        }
        ["--version" | "-V"] => {
            println!("rustro {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        _ => return err(format!("this is not a command\n\n{HELP}")),
    };
    if json {
        println!("{}", serde_json::to_string(&reply)?);
        return Ok(());
    }
    match reply {
        Reply::State(state) => {
            for p in &state.projects {
                println!("[{}] {}  {}", p.id, p.name, p.path);
                for w in &p.worktrees {
                    println!("    {}  {}", w.branch.as_deref().unwrap_or("(no branch)"), w.path);
                    for s in state.sessions.iter().filter(|s| s.cwd == w.path) {
                        println!("        #{} {} {:?}  {}", s.id, s.agent, s.status, if s.name.is_empty() { &s.title } else { &s.name });
                    }
                }
            }
        }
        Reply::Session(s) => println!("{}", s.id),
        Reply::Worktree(w) => println!("{}", w.path),
        Reply::Project(p) => println!("{}", p.id),
        Reply::Changes(all) => all.iter().for_each(|c| println!("{} {}", c.state, c.path)),
        Reply::Remote(None) => println!("off"),
        Reply::Remote(Some(r)) => println!("on: http://localhost:{} {}", r.port, r.hosts.join(" ")),
        Reply::Devices(all) => all.iter().for_each(|d| println!("{}  {:?}  {}", d.id, d.access, d.name)),
        Reply::Text(text) => println!("{text}"),
        Reply::Setup(None) => println!("nothing"),
        Reply::Setup(Some(s)) => print!("{}\n{}\n", if s.approved { "approved:" } else { "not approved yet:" }, s.text.trim_end()),
        Reply::Done | Reply::Hello { .. } | Reply::Error(_) => {}
    }
    Ok(())
}

fn wait(id: u32, time: Duration) -> Result<()> {
    let (client, incoming) = connect()?;
    let end = Instant::now() + time;
    let Reply::State(state) = client.call(Request::Watch)? else { return err("the server gave an unexpected answer") };
    let mut status = state.sessions.iter().find(|s| s.id == id).map_or_else(|| err("there is no such session"), |s| Ok(s.status))?;
    while status == Status::Working {
        match incoming.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok(Incoming::Event(Event::Session(s))) if s.id == id => status = s.status,
            Ok(Incoming::Lost) => return err("the server is gone"),
            Ok(_) => {}
            Err(_) => return err("it still works"),
        }
    }
    println!("{}", format!("{status:?}").to_lowercase());
    Ok(())
}

/// Passes on what an agent says about itself. It starts this and writes the event to our input.
fn report() -> Result<()> {
    let session = std::env::var("RUSTRO_SESSION").or_else(|_| err("not in a session"))?;
    let mut event = vec![];
    std::io::stdin().take(16 << 20).read_to_end(&mut event)?;
    let event = serde_json::from_slice(&event)?;
    if let Some(status) = agents::status_of_event(&event) {
        let conversation = agents::conversation_of_event(&event).map(String::from);
        connect()?.0.call(Request::Report { session: number(&session)?, status, conversation })?;
    }
    Ok(())
}

fn serve() -> Result<()> {
    let home = paths::home();
    let (tell, stopped) = channel();
    let hub = Hub::new(&home, move || {
        let _ = tell.send(());
    })?;
    let hub = hub.with_hook(std::env::current_exe()?);
    let _lock = server::listen(hub.clone(), &home)?;
    // The owner must still get in when the port is taken.
    if let Err(e) = hub.use_remote(rustro_remote::switch(&hub)) {
        eprintln!("rustro: other devices cannot connect: {e}");
    }
    eprintln!("Rustro's server runs in {}", home.display());
    let _ = stopped.recv();
    // The reply to the client that asked is on its way.
    std::thread::sleep(Duration::from_millis(100));
    let _ = std::fs::remove_file(server::socket(&home));
    Ok(())
}
