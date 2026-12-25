//! The server: it owns the terminals, so they live on when the window is closed. Every client, near or far, goes
//! through `Hub::connect` with what it is allowed to do.

use std::collections::{BTreeMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::devices::Devices;
use crate::outbox::{Next, Outbox};
use crate::proto::{self, Call, Event, FromServer, Remote, Reply, Request, State, Status};
use crate::screen::Size;
use crate::session::{OnChange, Session};
use crate::setup::{self, Approved};
use crate::store::Store;
use crate::{Error, Result, agents, err, lock, paths, worktree};

/// What a client may do; each level includes the ones before it.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// See what there is.
    Look,
    /// Type into the sessions that run, too.
    Talk,
    /// Start programs and change projects, too.
    Full,
    /// This user on this machine.
    Owner,
}

/// Every request is listed, so a new one cannot be forgotten here.
fn needs(request: &Request) -> Access {
    match request {
        Request::Read { .. }
        | Request::Hello { .. }
        | Request::Watch
        | Request::Changes { .. }
        | Request::Diff { .. }
        | Request::Setup { .. }
        | Request::Attach { .. }
        | Request::Detach { .. } => Access::Look,
        Request::Resize { .. } | Request::Rename { .. } => Access::Talk,
        Request::CreateWorktree { .. }
        | Request::RemoveWorktree { .. }
        | Request::RunSetup { .. }
        | Request::Commit { .. }
        | Request::Push { .. }
        | Request::PullRequest { .. }
        | Request::Start { .. }
        | Request::Continue { .. }
        | Request::Stop { .. }
        | Request::Close { .. } => Access::Full,
        Request::AddProject { .. }
        | Request::RemoveProject { .. }
        | Request::NewCode { .. }
        | Request::Devices
        | Request::Report { .. }
        | Request::GetRemote
        | Request::SetRemote { .. }
        | Request::RemoveDevice { .. }
        | Request::Shutdown => Access::Owner,
    }
}

/// What a session is called that runs the repository's own commands.
const SETUP: &str = "setup";
const MAX_SESSIONS: usize = 200;
const KEEP_EVERY: Duration = Duration::from_secs(5);

/// Opens or closes the way in from elsewhere.
pub type Switch = Box<dyn Fn(Option<&Remote>) -> Result<()> + Send + Sync>;

pub struct Hub {
    pub devices: Arc<Devices>,
    approved: Approved,
    remote_file: PathBuf,
    hook: Option<PathBuf>,
    kept: PathBuf,
    /// Held while files of sessions are written or removed.
    keeping: Mutex<()>,
    remote: OnceLock<Switch>,
    store: Mutex<Store>,
    sessions: Mutex<BTreeMap<u32, Arc<Session>>>,
    watchers: Mutex<Vec<Weak<Outbox>>>,
    next: AtomicU32,
    worktrees: PathBuf,
    on_shutdown: Box<dyn Fn() + Send + Sync>,
}

impl Hub {
    pub fn new(home: &Path, on_shutdown: impl Fn() + Send + Sync + 'static) -> Result<Arc<Self>> {
        paths::private_dir(home)?;
        let worktrees = if std::env::var_os("RUSTRO_HOME").is_some() { home.join("worktrees") } else { paths::user_home().join("rustro") };
        Ok(Arc::new(Hub {
            devices: Arc::new(Devices::open(home)?),
            approved: Approved::open(home)?,
            remote_file: home.join("remote.json"),
            remote: OnceLock::new(),
            hook: None,
            kept: home.join("sessions"),
            keeping: Default::default(),
            store: Mutex::new(Store::open(home)?),
            sessions: Default::default(),
            watchers: Default::default(),
            next: AtomicU32::new(1),
            worktrees,
            on_shutdown: Box::new(on_shutdown),
        }))
    }

    /// Puts new worktrees somewhere else.
    pub fn with_worktrees(self: Arc<Self>, dir: PathBuf) -> Arc<Self> {
        let mut hub = Arc::into_inner(self).expect("nobody uses the hub yet");
        hub.worktrees = dir;
        Arc::new(hub)
    }

    /// The program that agents start to say what they do: `rustro`, with `hook` as its argument.
    pub fn with_hook(self: Arc<Self>, program: PathBuf) -> Arc<Self> {
        let mut hub = Arc::into_inner(self).expect("nobody uses the hub yet");
        hub.hook = Some(program);
        Arc::new(hub)
    }

    fn tell(&self, event: Event) {
        let frame = proto::json_frame(&FromServer::Event { event });
        lock(&self.watchers).retain(|w| w.upgrade().inspect(|w| w.push(frame.clone())).is_some());
    }

    fn tell_projects(&self) {
        let projects = lock(&self.store).projects();
        self.tell(Event::Projects(projects));
    }

    fn session(&self, id: u32) -> Result<Arc<Session>> {
        lock(&self.sessions).get(&id).cloned().map_or_else(|| err("there is no such session"), Ok)
    }

    /// The folder of the project that a worktree belongs to.
    fn project_of(&self, path: &str) -> Result<PathBuf> {
        let projects = lock(&self.store).projects();
        let of = projects.into_iter().find(|p| p.worktrees.iter().any(|w| w.path == path));
        of.map_or_else(|| err("this folder is not in a project"), |p| Ok(p.path.into()))
    }

    /// Only folders of projects can be looked at or worked in, whoever asks.
    fn known(&self, path: &str) -> Result<PathBuf> {
        let known = lock(&self.store).projects().iter().flat_map(|p| &p.worktrees).any(|w| w.path == path);
        if known { Ok(path.into()) } else { err("this folder is not in a project") }
    }

    fn start(self: &Arc<Self>, cwd: &str, agent: &str, prompt: Option<&str>, size: Size) -> Result<Reply> {
        let cwd = self.known(cwd)?;
        let argv = match agent {
            agents::SHELL if prompt.is_none() => None,
            _ => Some(
                agents::command(agent, prompt, self.hook.as_deref())
                    .map_or_else(|| err(format!("{agent} is not known, or takes no first message")), Ok)?,
            ),
        };
        self.launch(cwd, agent, argv, size, None)
    }

    fn go_on(self: &Arc<Self>, id: u32, size: Size) -> Result<Reply> {
        let old = self.session(id)?;
        let info = old.info();
        if info.status != Status::Ended {
            return err("the session still runs");
        }
        let cwd = self.known(&info.cwd)?;
        let argv = old.conversation().and_then(|c| agents::continue_command(&info.agent, &c, self.hook.as_deref()));
        if argv.is_none() {
            return err("this session has no conversation to go on with");
        }
        self.launch(cwd, &info.agent, argv, size, Some(&old))
    }

    /// `old`: the session whose place the new one takes.
    fn launch(self: &Arc<Self>, cwd: PathBuf, agent: &str, argv: Option<Vec<String>>, size: Size, old: Option<&Session>) -> Result<Reply> {
        // Held until the session is in the list: a program that ends at once must be found there.
        let mut sessions = lock(&self.sessions);
        let old = old.map(|o| (o.info(), o.conversation()));
        if old.as_ref().is_some_and(|(o, _)| !sessions.contains_key(&o.id)) {
            return err("there is no such session");
        }
        if sessions.len() >= MAX_SESSIONS + usize::from(old.is_some()) {
            return err("there are too many sessions");
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let session = Session::start(id, agent, argv, cwd, size, self.on_change())?;
        sessions.insert(id, session.clone());
        if let Some((o, _)) = &old {
            sessions.remove(&o.id);
        }
        drop(sessions);
        if self.hook.is_some() && agent == "claude" {
            session.expect_report();
        }
        if let Some((o, conversation)) = old {
            session.rename(&o.name);
            if let Some(c) = conversation {
                session.in_conversation(c);
            }
            // The new file first: there is always one that knows the conversation.
            self.keep_all();
            self.forget(o.id);
        }
        let info = session.info();
        self.tell(Event::Session(info.clone()));
        Ok(Reply::Session(info))
    }

    fn on_change(self: &Arc<Self>) -> OnChange {
        let hub = Arc::downgrade(self);
        Arc::new(move |info| {
            if let Some(hub) = hub.upgrade() {
                hub.tell(Event::Session(info.clone()));
            }
        })
    }

    fn kept_file(&self, id: u32) -> PathBuf {
        self.kept.join(format!("{id}.json"))
    }

    /// For a session that is not in the list any more.
    fn forget(&self, id: u32) {
        let keeping = lock(&self.keeping);
        let _ = std::fs::remove_file(self.kept_file(id));
        drop(keeping);
        self.tell(Event::SessionClosed(id));
    }

    /// Lists the sessions of the last time, as ended, and keeps what the new ones show from now on.
    pub fn restore(self: &Arc<Self>) -> Result<()> {
        paths::private_dir(&self.kept)?;
        for entry in std::fs::read_dir(&self.kept)? {
            let file = entry?.path();
            let Some(id) = file.file_stem().and_then(|n| n.to_str()?.parse::<u32>().ok()) else { continue };
            // Also the number of a file that cannot be read is not given again: that would overwrite it.
            self.next.fetch_max(id.saturating_add(1), Ordering::Relaxed);
            match std::fs::read(&file).map_err(Error::from).and_then(|data| Ok(serde_json::from_slice(&data)?)) {
                Ok(kept) => drop(lock(&self.sessions).insert(id, Session::restore(kept, self.on_change()))),
                Err(e) => eprintln!("rustro: {} cannot be read: {e}", file.display()),
            }
        }
        let hub = Arc::downgrade(self);
        std::thread::Builder::new().name("keep".into()).spawn(move || {
            loop {
                std::thread::sleep(KEEP_EVERY);
                let Some(hub) = hub.upgrade() else { return };
                hub.keep_all();
            }
        })?;
        Ok(())
    }

    fn keep_all(&self) {
        let all: Vec<_> = lock(&self.sessions).iter().map(|(id, s)| (*id, s.clone())).collect();
        for (id, session) in all {
            let _keeping = lock(&self.keeping);
            if !lock(&self.sessions).contains_key(&id) {
                continue;
            }
            let Some(kept) = session.keep() else { continue };
            let saved = paths::private_dir(&self.kept)
                .map_err(Error::from)
                .and_then(|()| Ok(paths::write_private(&self.kept_file(id), &serde_json::to_vec(&kept)?)?));
            if let Err(e) = saved {
                eprintln!("rustro: session {id} could not be kept: {e}");
            }
        }
    }

    fn answer(self: &Arc<Self>, request: Request, access: Access, out: &Arc<Outbox>) -> Result<Reply> {
        if access < needs(&request) {
            return err("this device is not allowed to do that");
        }
        Ok(match request {
            Request::Hello { version } if version != proto::VERSION => {
                return err(format!("the server speaks version {} of the protocol", proto::VERSION));
            }
            Request::Hello { .. } => Reply::Hello { version: proto::VERSION, build: env!("CARGO_PKG_VERSION").into() },
            Request::Watch => {
                let mut watchers = lock(&self.watchers);
                watchers.retain(|w| w.upgrade().is_some_and(|w| !Arc::ptr_eq(&w, out)));
                watchers.push(Arc::downgrade(out));
                drop(watchers);
                Reply::State(State {
                    projects: lock(&self.store).projects(),
                    sessions: lock(&self.sessions).values().map(|s| s.info()).collect(),
                    agents: agents::AGENTS.iter().map(|a| a.name).chain([agents::SHELL]).map(String::from).collect(),
                })
            }
            Request::AddProject { path } => {
                let project = lock(&self.store).add(&path)?;
                self.tell_projects();
                Reply::Project(project)
            }
            Request::RemoveProject { project } => {
                lock(&self.store).remove(&project)?;
                self.tell_projects();
                Reply::Done
            }
            Request::CreateWorktree { project, name, base } => {
                let path = lock(&self.store).path(&project)?;
                let made = worktree::create(&path, &self.worktrees, &name, base.as_deref())?;
                self.tell_projects();
                // The worktree is there, whatever becomes of this.
                let folder = PathBuf::from(&made.path);
                if let Ok(Some(text)) = setup::read(&folder)
                    && self.approved.has(&path, &text)
                    && let Err(e) = self.launch(folder, SETUP, Some(setup::command(&text)), Size::new(120, 40), None)
                {
                    eprintln!("rustro: the setup of {} did not start: {e}", made.path);
                }
                Reply::Worktree(made)
            }
            Request::RemoveWorktree { project, path, force } => {
                let of = lock(&self.store).path(&project)?;
                if lock(&self.sessions).values().any(|s| {
                    let i = s.info();
                    i.cwd == path && i.status != Status::Ended
                }) {
                    return err("a session still runs in this worktree");
                }
                worktree::remove(&of, &path, force)?;
                self.tell_projects();
                Reply::Done
            }
            Request::Changes { path } => Reply::Changes(worktree::changes(&self.known(&path)?)?),
            Request::Diff { path, file } => Reply::Text(worktree::diff(&self.known(&path)?, &file)?),
            Request::Setup { path } => {
                let project = self.project_of(&path)?;
                Reply::Setup(setup::read(Path::new(&path))?.map(|text| proto::Setup { approved: self.approved.has(&project, &text), text }))
            }
            Request::RunSetup { path, text, cols, rows } => {
                let project = self.project_of(&path)?;
                if setup::read(Path::new(&path))?.as_ref() != Some(&text) {
                    return err("the file has changed since it was shown");
                }
                self.approved.add(&project, &text)?;
                self.launch(path.into(), SETUP, Some(setup::command(&text)), Size::new(cols, rows), None)?
            }
            Request::Commit { path, files, message } => {
                worktree::commit(&self.known(&path)?, &files, &message)?;
                Reply::Done
            }
            Request::Push { path } => {
                worktree::push(&self.known(&path)?)?;
                Reply::Done
            }
            Request::PullRequest { path, title, body } => Reply::Text(worktree::pull_request(&self.known(&path)?, &title, &body)?),
            Request::Start { cwd, agent, prompt, cols, rows } => self.start(&cwd, &agent, prompt.as_deref(), Size::new(cols, rows))?,
            Request::Continue { session, cols, rows } => self.go_on(session, Size::new(cols, rows))?,
            Request::Attach { session, cols, rows } => {
                let s = self.session(session)?;
                // One that may only look must not change how it looks for the others.
                let size = if access < Access::Talk { s.size() } else { Size::new(cols, rows) };
                s.attach(out, size);
                Reply::Done
            }
            Request::Detach { session } => {
                self.session(session)?.detach(out);
                Reply::Done
            }
            Request::Resize { session, cols, rows } => {
                self.session(session)?.resize(Size::new(cols, rows));
                Reply::Done
            }
            Request::Rename { session, name } => {
                self.session(session)?.rename(&name);
                Reply::Done
            }
            Request::Stop { session } => {
                self.session(session)?.stop();
                Reply::Done
            }
            Request::Read { session } => Reply::Text(self.session(session)?.text()),
            Request::Report { session, status, conversation } => {
                let session = self.session(session)?;
                if let Some(c) = conversation.filter(|c| agents::is_conversation(c)) {
                    session.in_conversation(c);
                }
                session.report(status);
                Reply::Done
            }
            Request::Close { session } => {
                if self.session(session)?.info().status != Status::Ended {
                    return err("the session still runs");
                }
                lock(&self.sessions).remove(&session);
                self.forget(session);
                Reply::Done
            }
            Request::NewCode { access } => Reply::Text(self.devices.new_code(access)?),
            Request::Devices => Reply::Devices(self.devices.list()),
            Request::GetRemote => Reply::Remote(self.saved_remote()?),
            Request::SetRemote { remote } => {
                self.set_remote(remote.as_ref())?;
                Reply::Done
            }
            Request::RemoveDevice { device } => {
                self.devices.remove(device)?;
                Reply::Done
            }
            Request::Shutdown => {
                self.stop_all();
                (self.on_shutdown)();
                Reply::Done
            }
        })
    }

    fn saved_remote(&self) -> Result<Option<Remote>> {
        match std::fs::read(&self.remote_file) {
            Ok(data) => Ok(serde_json::from_slice(&data)?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn set_remote(&self, remote: Option<&Remote>) -> Result<()> {
        let Some(switch) = self.remote.get() else { return err("this server takes no connections from elsewhere") };
        switch(remote)?;
        Ok(paths::write_private(&self.remote_file, &serde_json::to_vec_pretty(&remote)?)?)
    }

    /// Opens the way in as it was when the server ran last. At first there is none.
    pub fn use_remote(&self, switch: Switch) -> Result<()> {
        let saved = self.saved_remote()?;
        let switch = self.remote.get_or_init(|| switch);
        if saved.is_some() { switch(saved.as_ref()) } else { Ok(()) }
    }

    /// Ends all sessions and keeps what they showed last.
    pub fn stop_all(&self) {
        let all: Vec<_> = lock(&self.sessions).values().cloned().collect();
        all.iter().for_each(|s| s.stop());
        for _ in 0..35 {
            if all.iter().all(|s| s.info().status == Status::Ended) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        self.keep_all();
    }

    /// Serves one client until it leaves.
    pub fn connect(self: &Arc<Self>, mut from: impl Read, mut to: impl Write + Send + 'static, access: Access) {
        let out = Arc::new(Outbox::default());
        let mut attached = HashSet::new();
        let (hub, sender) = (self.clone(), out.clone());
        let writer = std::thread::spawn(move || {
            loop {
                match sender.next() {
                    Next::Send(frame) => {
                        if proto::write_frame(&mut to, &frame).is_err() {
                            break sender.close();
                        }
                    }
                    Next::Screen(id) => match hub.session(id) {
                        Ok(s) => s.resend(&sender),
                        Err(_) => sender.forget(id),
                    },
                    Next::Closed => break,
                }
            }
        });
        while let Ok(Some((kind, body))) = proto::read_frame(&mut from, proto::MAX_CLIENT_FRAME) {
            match kind {
                proto::DATA => {
                    // Typing has no reply; a session that ended says so itself.
                    if access >= Access::Talk
                        && let Some((id, data)) = proto::split_session(&body)
                        && let Ok(s) = self.session(id)
                    {
                        let _ = s.typed(data);
                    }
                }
                proto::JSON => {
                    let Ok(call) = serde_json::from_slice::<Call>(&body) else { break };
                    if let Request::Attach { session, .. } = call.request {
                        attached.insert(session);
                    }
                    let reply = self.answer(call.request, access, &out).unwrap_or_else(|e| Reply::Error(e.0));
                    out.push(proto::json_frame(&FromServer::Reply { id: call.id, reply }));
                }
                _ => break,
            }
        }
        for s in attached.into_iter().filter_map(|id| self.session(id).ok()) {
            s.detach(&out);
        }
        out.close();
        let _ = writer.join();
    }
}

#[cfg(unix)]
pub use local::{listen, socket};

#[cfg(unix)]
mod local {
    use std::os::unix::net::{UnixListener, UnixStream};

    use super::*;

    pub fn socket(home: &Path) -> PathBuf {
        home.join("socket")
    }

    /// Serves this user on this machine. The folder of the socket is closed to everybody else. The file that comes back
    /// is a lock that shows that this server runs; keep it.
    pub fn listen(hub: Arc<Hub>, home: &Path) -> Result<std::fs::File> {
        paths::private_dir(home)?;
        let held = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(home.join("lock"))?;
        if held.try_lock().is_err() {
            return err("Rustro's server already runs");
        }
        hub.restore()?;
        let path = socket(home);
        // Whoever made it is gone: the lock is ours.
        let _ = std::fs::remove_file(&path);
        let listener = UnixListener::bind(&path)?;
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let hub = hub.clone();
                std::thread::spawn(move || {
                    let Ok(to) = stream.try_clone() else { return };
                    let from: UnixStream = stream;
                    hub.connect(std::io::BufReader::new(&from), to, Access::Owner);
                    let _ = from.shutdown(std::net::Shutdown::Both);
                });
            }
        });
        Ok(held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels_include_the_ones_before() {
        assert!(Access::Look < Access::Talk && Access::Talk < Access::Full && Access::Full < Access::Owner);
        assert_eq!(needs(&Request::Shutdown), Access::Owner);
        assert_eq!(needs(&Request::Start { cwd: String::new(), agent: String::new(), prompt: None, cols: 1, rows: 1 }), Access::Full);
    }
}
