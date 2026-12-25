//! The protocol. A frame is a length (u32, big endian), a kind (one byte) and a body. Requests, replies and events are
//! JSON; what a terminal prints and what is typed into it are bytes after the number of the session.

use std::io::{self, Read, Write};

use serde::{Deserialize, Serialize};

use crate::devices::Device;
use crate::server::Access;

/// Changes when an older client could no longer talk to the server.
pub const VERSION: u32 = 1;
pub const MAX_FRAME: usize = 32 << 20;
/// The most that one client may send in a frame: nothing it has to say is longer.
pub const MAX_CLIENT_FRAME: usize = 1 << 20;

pub const JSON: u8 = b'j';
/// Server: more output of a session. Client: typed bytes.
pub const DATA: u8 = b'd';
/// Server: all of a session's screen, after its columns and rows (u16 each). What the client had of it is to be thrown
/// away. It also comes when another client has changed the size.
pub const SCREEN: u8 = b's';

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    Hello {
        version: u32,
    },
    /// Everything there is; from then on the client gets events.
    Watch,
    AddProject {
        path: String,
    },
    RemoveProject {
        project: String,
    },
    CreateWorktree {
        project: String,
        name: String,
        #[serde(default)]
        base: Option<String>,
    },
    RemoveWorktree {
        project: String,
        path: String,
        #[serde(default)]
        force: bool,
    },
    Changes {
        path: String,
    },
    Diff {
        path: String,
        file: String,
    },
    /// What the repository wants to be run in a new worktree. It runs by itself once this text was approved.
    Setup {
        path: String,
    },
    /// Approves the text and runs it, if it is still the one in the file.
    RunSetup {
        path: String,
        text: String,
        cols: u16,
        rows: u16,
    },
    /// Commits these files as they are, and nothing else.
    Commit {
        path: String,
        files: Vec<String>,
        message: String,
    },
    /// Sends the branch to where it belongs, or to `origin`.
    Push {
        path: String,
    },
    /// Opens a pull request for the branch with the `gh` command. The answer is its address. Without a title the commits
    /// give the text.
    PullRequest {
        path: String,
        #[serde(default)]
        title: String,
        #[serde(default)]
        body: String,
    },
    Start {
        cwd: String,
        agent: String,
        #[serde(default)]
        prompt: Option<String>,
        cols: u16,
        rows: u16,
    },
    Attach {
        session: u32,
        cols: u16,
        rows: u16,
    },
    Detach {
        session: u32,
    },
    Resize {
        session: u32,
        cols: u16,
        rows: u16,
    },
    Rename {
        session: u32,
        name: String,
    },
    Stop {
        session: u32,
    },
    /// Goes on with the conversation of a session that has ended, in a new session that takes its place.
    Continue {
        session: u32,
        cols: u16,
        rows: u16,
    },
    /// The text on the screen of a session.
    Read {
        session: u32,
    },
    /// An agent says what it does.
    Report {
        session: u32,
        status: Status,
        /// The agent's own name for the conversation, once there is something in it.
        #[serde(default)]
        conversation: Option<String>,
    },
    /// Forgets a session that has ended.
    Close {
        session: u32,
    },
    /// A code that lets one device in, once.
    NewCode {
        access: Access,
    },
    Devices,
    /// None: no connections from elsewhere.
    SetRemote {
        remote: Option<Remote>,
    },
    GetRemote,
    RemoveDevice {
        device: u32,
    },
    Shutdown,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Call {
    pub id: u64,
    #[serde(flatten)]
    pub request: Request,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Reply {
    Done,
    Hello { version: u32, build: String },
    State(State),
    Project(Project),
    Worktree(Worktree),
    Session(SessionInfo),
    Changes(Vec<Change>),
    Devices(Vec<Device>),
    Remote(Option<Remote>),
    Setup(Option<Setup>),
    Text(String),
    Error(String),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    Session(SessionInfo),
    SessionClosed(u32),
    Projects(Vec<Project>),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(untagged)]
pub enum FromServer {
    Reply { id: u64, reply: Reply },
    Event { event: Event },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq, Default)]
pub struct State {
    pub projects: Vec<Project>,
    pub sessions: Vec<SessionInfo>,
    pub agents: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Project {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default)]
    pub worktrees: Vec<Worktree>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: String,
    pub branch: Option<String>,
    /// The project's own folder, which cannot be removed.
    pub main: bool,
}

/// Where connections from elsewhere come in. Always on this machine only: something else brings them here.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub port: u16,
    /// The names that the tunnel or VPN gives this machine, besides localhost.
    #[serde(default)]
    pub hosts: Vec<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    /// The two letters of `git status`.
    pub state: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Working,
    /// It asks for something.
    Waiting,
    Idle,
    Ended,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub id: u32,
    pub agent: String,
    pub cwd: String,
    pub name: String,
    pub title: String,
    pub status: Status,
    pub created: u64,
    pub exit_code: Option<u32>,
    /// Its conversation can be gone on with after it has ended.
    #[serde(default)]
    pub can_continue: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Setup {
    pub text: String,
    pub approved: bool,
}

pub fn frame(kind: u8, parts: &[&[u8]]) -> Vec<u8> {
    let len: usize = parts.iter().map(|p| p.len()).sum();
    let mut out = Vec::with_capacity(5 + len);
    out.extend_from_slice(&(len as u32).to_be_bytes());
    out.push(kind);
    parts.iter().for_each(|p| out.extend_from_slice(p));
    out
}

pub fn json_frame(value: &impl Serialize) -> Vec<u8> {
    frame(JSON, &[&serde_json::to_vec(value).expect("the protocol's types are JSON")])
}

pub fn session_frame(kind: u8, session: u32, data: &[u8]) -> Vec<u8> {
    frame(kind, &[&session.to_be_bytes(), data])
}

/// The number of the session and the bytes for it.
pub fn split_session(body: &[u8]) -> Option<(u32, &[u8])> {
    let (id, data) = body.split_first_chunk::<4>()?;
    Some((u32::from_be_bytes(*id), data))
}

pub fn screen_frame(session: u32, cols: u16, rows: u16, data: &[u8]) -> Vec<u8> {
    frame(SCREEN, &[&session.to_be_bytes(), &cols.to_be_bytes(), &rows.to_be_bytes(), data])
}

/// The columns, the rows and the output of a screen, after `split_session`.
pub fn split_screen(body: &[u8]) -> Option<(u16, u16, &[u8])> {
    let (size, data) = body.split_first_chunk::<4>()?;
    Some((u16::from_be_bytes([size[0], size[1]]), u16::from_be_bytes([size[2], size[3]]), data))
}

/// None at the end of the stream, if it ends between two frames.
pub fn read_frame(from: &mut impl Read, max: usize) -> io::Result<Option<(u8, Vec<u8>)>> {
    let mut head = [0; 5];
    if from.read(&mut head[..1])? == 0 {
        return Ok(None);
    }
    from.read_exact(&mut head[1..])?;
    let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
    if len > max {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("a frame of {len} bytes is too long")));
    }
    let mut body = vec![0; len];
    from.read_exact(&mut body)?;
    Ok(Some((head[4], body)))
}

pub fn write_frame(to: &mut impl Write, frame: &[u8]) -> io::Result<()> {
    to.write_all(frame)?;
    to.flush()
}
