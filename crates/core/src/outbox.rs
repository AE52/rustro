//! What is still to be sent to one client. A client that is slow does not hold a terminal back and is not disconnected
//! either: what it missed is dropped, and it gets the whole screen once it has caught up.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Condvar, Mutex};

use crate::lock;
use crate::proto::{DATA, session_frame};

/// The most output of one session that waits for a client.
pub const BACKLOG: usize = 2 << 20;

#[derive(Default)]
struct Waiting {
    frames: VecDeque<(Option<u32>, Vec<u8>)>,
    bytes: HashMap<u32, usize>,
    behind: HashSet<u32>,
    closed: bool,
}

#[derive(Default)]
pub struct Outbox {
    waiting: Mutex<Waiting>,
    more: Condvar,
}

pub enum Next {
    Send(Vec<u8>),
    /// The client has read all and needs this session's screen.
    Screen(u32),
    Closed,
}

impl Outbox {
    pub fn push(&self, frame: Vec<u8>) {
        lock(&self.waiting).frames.push_back((None, frame));
        self.more.notify_one();
    }

    /// Call it with the session's screen locked, so that nothing is lost or sent twice.
    pub fn output(&self, session: u32, data: &[u8]) {
        let mut w = lock(&self.waiting);
        if w.closed || w.behind.contains(&session) {
            return;
        }
        let bytes = w.bytes.entry(session).or_default();
        *bytes += data.len();
        if *bytes > BACKLOG {
            w.bytes.remove(&session);
            w.frames.retain(|(of, _)| *of != Some(session));
            w.behind.insert(session);
        } else {
            w.frames.push_back((Some(session), session_frame(DATA, session, data)));
        }
        self.more.notify_one();
    }

    /// The whole screen; what waits of the session is older. With the session's screen locked, as above.
    pub fn screen(&self, session: u32, frame: Vec<u8>) {
        let mut w = lock(&self.waiting);
        w.frames.retain(|(of, _)| *of != Some(session));
        w.bytes.remove(&session);
        w.behind.remove(&session);
        w.frames.push_back((None, frame));
        self.more.notify_one();
    }

    pub fn forget(&self, session: u32) {
        let mut w = lock(&self.waiting);
        w.frames.retain(|(of, _)| *of != Some(session));
        w.bytes.remove(&session);
        w.behind.remove(&session);
    }

    pub fn close(&self) {
        lock(&self.waiting).closed = true;
        self.more.notify_all();
    }

    /// Waits until there is something to do.
    pub fn next(&self) -> Next {
        let mut w = lock(&self.waiting);
        loop {
            if let Some((of, frame)) = w.frames.pop_front() {
                if let Some(bytes) = of.and_then(|s| w.bytes.get_mut(&s)) {
                    *bytes = bytes.saturating_sub(frame.len() - 9);
                }
                return Next::Send(frame);
            }
            if w.closed {
                return Next::Closed;
            }
            if let Some(&session) = w.behind.iter().next() {
                return Next::Screen(session);
            }
            w = self.more.wait(w).unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::SCREEN;

    #[test]
    fn a_slow_client_gets_the_screen_instead_of_what_it_missed() {
        let out = Outbox::default();
        out.push(b"other".to_vec());
        for _ in 0..5 {
            out.output(1, &vec![b'x'; BACKLOG / 4]);
        }
        out.output(2, b"kept");
        assert!(matches!(out.next(), Next::Send(f) if f == b"other"));
        assert!(matches!(out.next(), Next::Send(f) if f == session_frame(DATA, 2, b"kept")));
        assert!(matches!(out.next(), Next::Screen(1)));
        out.output(1, b"still behind");
        out.screen(1, session_frame(SCREEN, 1, b"all"));
        out.output(1, b"new");
        assert!(matches!(out.next(), Next::Send(f) if f == session_frame(SCREEN, 1, b"all")));
        assert!(matches!(out.next(), Next::Send(f) if f == session_frame(DATA, 1, b"new")));
        out.close();
        assert!(matches!(out.next(), Next::Closed));
    }
}
