//! A program in a terminal, and the clients that look at it.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use portable_pty::{CommandBuilder, MasterPty, PtySize, native_pty_system};

use crate::outbox::Outbox;
use crate::proto::{SessionInfo, Status, screen_frame};
use crate::screen::{Screen, Size};
use crate::{Error, Result, agents, err, lock, now};

const SILENT_START: Duration = Duration::from_secs(4);

/// Is told when what others see of the session has changed.
pub type OnChange = Arc<dyn Fn(&SessionInfo) + Send + Sync>;

struct View {
    screen: Screen,
    clients: Vec<Weak<Outbox>>,
}

impl View {
    fn frame(&self, id: u32) -> Vec<u8> {
        let size = self.screen.size();
        screen_frame(id, size.cols, size.rows, &self.screen.snapshot())
    }
}

/// What is kept of a session on the disk.
#[derive(Serialize, Deserialize)]
pub struct Kept {
    info: SessionInfo,
    conversation: Option<String>,
    cols: u16,
    rows: u16,
    screen: String,
}

struct Pty {
    input: Mutex<Box<dyn Write + Send>>,
    /// None: the program has ended, and Windows was told to close its terminal.
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    pid: Option<u32>,
}

pub struct Session {
    info: Mutex<SessionInfo>,
    view: Mutex<View>,
    /// None: it ran before the server was started.
    pty: Option<Pty>,
    conversation: Mutex<Option<String>>,
    /// Something has changed since it was kept last.
    changed: AtomicBool,
    /// The agent says itself what it does; its title is not asked any more.
    reports: AtomicBool,
    on_change: OnChange,
}

fn pty_size(s: Size) -> PtySize {
    PtySize { cols: s.cols, rows: s.rows, pixel_width: 0, pixel_height: 0 }
}

/// The user's shell reads its own files first, so an agent has the PATH it has in any terminal. The program and its
/// arguments are given to the shell as they are and never become part of a script.
fn command(argv: Option<Vec<String>>, cwd: &str, id: u32) -> CommandBuilder {
    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "/bin/sh".into());
    let mut c = if cfg!(windows) {
        let mut argv = argv.unwrap_or_else(|| vec!["powershell.exe".into()]).into_iter();
        let mut c = CommandBuilder::new(argv.next().unwrap_or_default());
        c.args(argv);
        c
    } else {
        let mut c = CommandBuilder::new(&shell);
        c.arg("-l");
        if let Some(argv) = argv {
            if shell.ends_with("/fish") {
                c.args(["-i", "-c", "exec $argv"]);
            } else {
                c.args(["-i", "-c", "exec \"$@\"", "rustro"]);
            }
            c.args(argv);
        }
        c
    };
    c.cwd(cwd);
    // The server may have been started by an agent; this one is not its child.
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(|n| n == "CLAUDECODE" || n.starts_with("CLAUDE_CODE_") || n == "NO_COLOR") {
            c.env_remove(name);
        }
    }
    c.env("TERM", "xterm-256color");
    c.env("COLORTERM", "truecolor");
    c.env("TERM_PROGRAM", "Rustro");
    c.env("RUSTRO_SESSION", id.to_string());
    c
}

impl Session {
    pub fn start(id: u32, agent: &str, argv: Option<Vec<String>>, cwd: PathBuf, size: Size, on_change: OnChange) -> Result<Arc<Self>> {
        let fail = |e: anyhow_like::Any| Error(format!("the terminal could not be opened: {e}"));
        let cwd = cwd.to_string_lossy().into_owned();
        let pair = native_pty_system().openpty(pty_size(size)).map_err(|e| fail(e.into()))?;
        let mut child = pair.slave.spawn_command(command(argv, &cwd, id)).map_err(|e| fail(e.into()))?;
        drop(pair.slave);
        let mut output = pair.master.try_clone_reader().map_err(|e| fail(e.into()))?;
        let input = pair.master.take_writer().map_err(|e| fail(e.into()))?;
        let session = Arc::new(Session {
            info: Mutex::new(SessionInfo {
                id,
                agent: agent.into(),
                cwd,
                name: String::new(),
                title: String::new(),
                status: Status::Idle,
                created: now(),
                exit_code: None,
                can_continue: false,
            }),
            view: Mutex::new(View { screen: Screen::new(size), clients: vec![] }),
            pty: Some(Pty { input: Mutex::new(input), master: Mutex::new(Some(pair.master)), pid: child.process_id() }),
            conversation: Mutex::new(None),
            changed: AtomicBool::new(true),
            reports: AtomicBool::new(false),
            on_change,
        });
        let me = session.clone();
        std::thread::Builder::new().name(format!("session {id}")).spawn(move || {
            // On Windows the output does not end with the program, only with the terminal.
            #[cfg(windows)]
            let ended = {
                let me = me.clone();
                std::thread::spawn(move || {
                    let code = child.wait().map_or(1, |s| s.exit_code());
                    std::thread::sleep(Duration::from_millis(100));
                    drop(me.pty.as_ref().and_then(|p| lock(&p.master).take()));
                    code
                })
            };
            let mut buf = vec![0; 64 << 10];
            while let Ok(n @ 1..) = output.read(&mut buf) {
                me.printed(&buf[..n]);
            }
            #[cfg(windows)]
            let code = ended.join().unwrap_or(1);
            #[cfg(unix)]
            let code = child.wait().map_or(1, |s| s.exit_code());
            me.change(|i| {
                i.status = Status::Ended;
                i.exit_code = Some(code);
            });
        })?;
        Ok(session)
    }

    /// A session as it was when it was kept. Its program is gone.
    pub fn restore(kept: Kept, on_change: OnChange) -> Arc<Self> {
        let mut info = kept.info;
        info.status = Status::Ended;
        let mut screen = Screen::new(Size::new(kept.cols, kept.rows));
        screen.feed(kept.screen.as_bytes());
        Arc::new(Session {
            info: Mutex::new(info),
            view: Mutex::new(View { screen, clients: vec![] }),
            pty: None,
            conversation: Mutex::new(kept.conversation),
            changed: AtomicBool::new(false),
            reports: AtomicBool::new(false),
            on_change,
        })
    }

    /// What to keep of it. None: nothing has changed since the last time.
    pub fn keep(&self) -> Option<Kept> {
        self.changed.swap(false, Ordering::Relaxed).then(|| {
            let (size, screen) = {
                let v = lock(&self.view);
                (v.screen.size(), v.screen.snapshot())
            };
            let screen = String::from_utf8_lossy(&screen).into_owned();
            Kept { info: self.info(), conversation: self.conversation(), cols: size.cols, rows: size.rows, screen }
        })
    }

    pub fn conversation(&self) -> Option<String> {
        lock(&self.conversation).clone()
    }

    /// The conversation that the agent is in, so that it can be gone on with later.
    pub fn in_conversation(&self, name: String) {
        *lock(&self.conversation) = Some(name);
        self.changed.store(true, Ordering::Relaxed);
        self.change(|i| i.can_continue = true);
    }

    fn printed(&self, data: &[u8]) {
        let told = {
            let mut v = lock(&self.view);
            let told = v.screen.feed(data);
            let id = lock(&self.info).id;
            v.clients.retain(|c| c.upgrade().inspect(|c| c.output(id, data)).is_some());
            told
        };
        self.changed.store(true, Ordering::Relaxed);
        if !told.answers.is_empty() {
            let _ = self.write(told.answers.as_bytes());
        }
        if told.title.is_some() || told.bell {
            let guess = !self.reports.load(Ordering::Relaxed);
            self.change(|i| {
                if guess && told.bell && i.agent != agents::SHELL && i.status == Status::Idle {
                    i.status = Status::Waiting;
                }
                if let Some(title) = told.title {
                    if guess
                        && i.agent != agents::SHELL
                        && let Some(status) = agents::status_of_title(&title)
                    {
                        // An agent that asked for something still waits while its title only says that it does not work.
                        if !(i.status == Status::Waiting && status == Status::Idle) {
                            i.status = status;
                        }
                    }
                    i.title = title;
                }
            });
        }
    }

    fn change(&self, how: impl FnOnce(&mut SessionInfo)) {
        let now = {
            let mut info = lock(&self.info);
            let before = info.clone();
            how(&mut info);
            (*info != before).then(|| info.clone())
        };
        if let Some(info) = now {
            self.changed.store(true, Ordering::Relaxed);
            (self.on_change)(&info);
        }
    }

    /// For an agent that reports by itself. One that has not said anything after a while asks something first, such as
    /// whether it may trust the folder.
    pub fn expect_report(self: &Arc<Self>) {
        let me = Arc::downgrade(self);
        std::thread::spawn(move || {
            std::thread::sleep(SILENT_START);
            if let Some(me) = me.upgrade().filter(|me| !me.reports.load(Ordering::Relaxed)) {
                me.change(|i| {
                    if i.status == Status::Idle {
                        i.status = Status::Waiting;
                    }
                });
            }
        });
    }

    /// What the agent says that it does.
    pub fn report(&self, status: Status) {
        self.reports.store(true, Ordering::Relaxed);
        self.change(|i| {
            if i.status != Status::Ended && status != Status::Ended {
                i.status = status;
            }
        });
    }

    pub fn info(&self) -> SessionInfo {
        lock(&self.info).clone()
    }

    pub fn text(&self) -> String {
        lock(&self.view).screen.text()
    }

    pub fn rename(&self, name: &str) {
        self.change(|i| i.name = name.chars().filter(|c| !c.is_control()).take(100).collect());
    }

    fn write(&self, data: &[u8]) -> Result<()> {
        let Some(pty) = &self.pty else { return err("the session has ended") };
        let mut input = lock(&pty.input);
        input.write_all(data)?;
        Ok(input.flush()?)
    }

    /// What a person typed. It answers whatever the agent asked for.
    pub fn typed(&self, data: &[u8]) -> Result<()> {
        if lock(&self.info).status == Status::Ended {
            return err("the session has ended");
        }
        self.write(data)?;
        self.change(|i| {
            if i.status == Status::Waiting {
                i.status = Status::Idle
            }
        });
        Ok(())
    }

    pub fn attach(&self, client: &Arc<Outbox>, size: Size) {
        self.resize(size);
        let mut v = lock(&self.view);
        v.clients.retain(|c| c.upgrade().is_some_and(|c| !Arc::ptr_eq(&c, client)));
        v.clients.push(Arc::downgrade(client));
        client.screen(self.info().id, v.frame(self.info().id));
    }

    /// Sends the whole screen again to a client that was behind.
    pub fn resend(&self, client: &Arc<Outbox>) {
        let v = lock(&self.view);
        client.screen(self.info().id, v.frame(self.info().id));
    }

    pub fn detach(&self, client: &Arc<Outbox>) {
        let mut v = lock(&self.view);
        v.clients.retain(|c| c.upgrade().is_some_and(|c| !Arc::ptr_eq(&c, client)));
        client.forget(self.info().id);
    }

    pub fn size(&self) -> Size {
        lock(&self.view).screen.size()
    }

    /// The last client that says a size decides.
    pub fn resize(&self, size: Size) {
        let mut v = lock(&self.view);
        if v.screen.size() != size {
            v.screen.resize(size);
            if let Some(pty) = &self.pty {
                let _ = lock(&pty.master).as_ref().map(|m| m.resize(pty_size(size)));
            }
            // The others would go on drawing with the size it had.
            let id = lock(&self.info).id;
            let frame = v.frame(id);
            v.clients.iter().filter_map(Weak::upgrade).for_each(|c| c.screen(id, frame.clone()));
        }
    }

    /// Asks the program and all it has started to end, and makes them after a while.
    pub fn stop(self: &Arc<Self>) {
        let Some(pid) = self.pty.as_ref().and_then(|p| p.pid).filter(|_| self.info().status != Status::Ended) else { return };
        signal(pid, false);
        let me = self.clone();
        std::thread::spawn(move || {
            for _ in 0..30 {
                std::thread::sleep(Duration::from_millis(100));
                if me.info().status == Status::Ended {
                    return;
                }
            }
            signal(pid, true);
        });
    }
}

/// The program leads a group of its own, as every program in a new terminal does.
#[cfg(unix)]
fn signal(pid: u32, hard: bool) {
    let Ok(pid @ 2..) = i32::try_from(pid) else { return };
    // SAFETY: only sends a signal; the child was not waited for yet, so the number is still its own.
    unsafe { libc::kill(-pid, if hard { libc::SIGKILL } else { libc::SIGHUP }) };
}

#[cfg(windows)]
fn signal(pid: u32, _: bool) {
    let _ = std::process::Command::new("taskkill").args(["/T", "/F", "/PID", &pid.to_string()]).output();
}

/// portable-pty's errors are of a crate that nothing else here needs.
mod anyhow_like {
    pub type Any = Box<dyn std::error::Error + Send + Sync>;
}
