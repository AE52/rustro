//! The connection to the server. Output is worked into the screens on a thread of its own; the window is only told that
//! something is new, and only once until it has looked.

use std::collections::HashMap;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use rustro_core::client::{Client, Incoming};
use rustro_core::proto::{Event, Reply, Request, State};
use rustro_core::screen::{Screen, Size};
use rustro_core::{Result, err, lock, paths};

struct Shown {
    screen: Arc<Mutex<Screen>>,
    /// The size it has room for in this window.
    room: Size,
}

pub struct Link {
    pub client: Client,
    pub state: Mutex<State>,
    screens: Mutex<HashMap<u32, Shown>>,
    pub lost: AtomicBool,
    told: AtomicBool,
    wake: UnboundedSender<()>,
}

/// The server is the program next to this one.
fn start_server() -> Result<()> {
    let name = if cfg!(windows) { "rustro.exe" } else { "rustro" };
    let program = std::env::current_exe()?.parent().map_or_else(|| PathBuf::from(name), |d| d.join(name));
    let mut command = Command::new(&program);
    command.arg("server").current_dir(paths::user_home()).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    // Its own group: it stays when the app and the terminal that started the app are gone.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut command, 0);
    match command.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
            Ok(())
        }
        Err(e) => err(format!("{} cannot be started: {e}", program.display())),
    }
}

impl Link {
    pub fn open() -> Result<(Arc<Self>, UnboundedReceiver<()>)> {
        let home = paths::home();
        let (client, incoming) = Client::local(&home).or_else(|_| {
            start_server()?;
            let mut last = err("the server did not start");
            for _ in 0..50 {
                std::thread::sleep(Duration::from_millis(50));
                last = Client::local(&home);
                if last.is_ok() {
                    break;
                }
            }
            last
        })?;
        let Reply::State(state) = client.call(Request::Watch)? else { return err("the server gave an unexpected answer") };
        let (wake, woken) = unbounded();
        let link = Arc::new(Link {
            client,
            state: Mutex::new(state),
            screens: Default::default(),
            lost: AtomicBool::new(false),
            told: AtomicBool::new(false),
            wake,
        });
        let me = link.clone();
        std::thread::spawn(move || {
            for next in incoming {
                me.take(next);
                if !me.told.swap(true, Ordering::AcqRel) && me.wake.unbounded_send(()).is_err() {
                    break;
                }
            }
        });
        Ok((link, woken))
    }

    fn take(&self, next: Incoming) {
        match next {
            Incoming::Output(id, data) => {
                if let Some(s) = self.screen(id) {
                    lock(&s).feed(&data);
                }
            }
            // Another client may have changed the size, so it comes along.
            Incoming::Screen(id, size, data) => {
                if let Some(s) = self.screen(id) {
                    let mut s = lock(&s);
                    *s = Screen::new(size);
                    s.feed(&data);
                }
            }
            Incoming::Event(Event::Projects(all)) => lock(&self.state).projects = all,
            Incoming::Event(Event::Session(info)) => {
                let sessions = &mut lock(&self.state).sessions;
                match sessions.iter_mut().find(|s| s.id == info.id) {
                    Some(old) => *old = info,
                    None => sessions.push(info),
                }
            }
            Incoming::Event(Event::SessionClosed(id)) => {
                lock(&self.state).sessions.retain(|s| s.id != id);
                lock(&self.screens).remove(&id);
            }
            Incoming::Lost => self.lost.store(true, Ordering::Release),
        }
    }

    /// Call it before looking at what is new.
    pub fn looked(&self) {
        self.told.store(false, Ordering::Release);
    }

    pub fn screen(&self, id: u32) -> Option<Arc<Mutex<Screen>>> {
        lock(&self.screens).get(&id).map(|s| s.screen.clone())
    }

    /// The room a terminal has in the window. The first time this also asks for its screen. Does not wait.
    pub fn show(self: &Arc<Self>, id: u32, room: Size) {
        let request = {
            let mut screens = lock(&self.screens);
            match screens.get_mut(&id) {
                Some(s) if s.room == room => return,
                Some(s) => {
                    s.room = room;
                    lock(&s.screen).resize(room);
                    Request::Resize { session: id, cols: room.cols, rows: room.rows }
                }
                None => {
                    screens.insert(id, Shown { screen: Arc::new(Mutex::new(Screen::new(room))), room });
                    Request::Attach { session: id, cols: room.cols, rows: room.rows }
                }
            }
        };
        self.send(request);
    }

    /// Takes the size back that another client, such as a phone, has given the terminal.
    pub fn claim(self: &Arc<Self>, id: u32) {
        let screens = lock(&self.screens);
        let Some(room) = screens.get(&id).filter(|s| lock(&s.screen).size() != s.room).map(|s| s.room) else { return };
        drop(screens);
        self.send(Request::Resize { session: id, cols: room.cols, rows: room.rows });
    }

    fn send(self: &Arc<Self>, request: Request) {
        let me = self.clone();
        std::thread::spawn(move || me.client.call(request));
    }
}
