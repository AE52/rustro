//! What every part of Rustro shares: the terminals and agents of one machine, its git worktrees, and the protocol that
//! the desktop app, the command line and remote clients speak.

/// The terminal that `screen` is made of, for those that draw it.
pub use alacritty_terminal;

/// Sockets that are files. Windows has them, too, but Rust's own library does not offer them there.
pub mod local {
    #[cfg(unix)]
    pub use std::os::unix::net::{UnixListener, UnixStream};
    #[cfg(windows)]
    pub use uds_windows::{UnixListener, UnixStream};
}

pub mod agents;
pub mod client;
pub mod devices;
pub mod outbox;
pub mod paths;
pub mod proto;
pub mod screen;
pub mod server;
pub mod session;
pub mod setup;
pub mod store;
pub mod worktree;

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error as a person reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error(e.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error(e.to_string())
    }
}

pub fn err<T>(text: impl Into<String>) -> Result<T> {
    Err(Error(text.into()))
}

/// A panic in one thread must not take the others down with a poisoned lock.
pub fn lock<T: ?Sized>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}
