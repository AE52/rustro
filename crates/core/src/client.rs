//! A connection to a server, for the desktop app and the command line.

use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::proto::{self, Call, Event, FromServer, Reply, Request};
use crate::screen::Size;
use crate::{Error, Result, err, lock};

/// What the server says without being asked.
#[derive(Debug)]
pub enum Incoming {
    Event(Event),
    Output(u32, Vec<u8>),
    Screen(u32, Size, Vec<u8>),
    /// The connection is gone. Nothing comes after this.
    Lost,
}

type Waiting = Arc<Mutex<Option<HashMap<u64, Sender<Reply>>>>>;

#[derive(Clone)]
pub struct Client {
    to: Arc<Mutex<Box<dyn Write + Send>>>,
    waiting: Waiting,
    next: Arc<AtomicU64>,
}

const PATIENCE: Duration = Duration::from_secs(60);

impl Client {
    pub fn new(from: impl Read + Send + 'static, to: impl Write + Send + 'static) -> Result<(Self, Receiver<Incoming>)> {
        let (tell, incoming) = channel();
        let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
        let waits = waiting.clone();
        std::thread::spawn(move || {
            let mut from = BufReader::with_capacity(64 << 10, from);
            while let Ok(Some((kind, body))) = proto::read_frame(&mut from, proto::MAX_FRAME) {
                let next = match kind {
                    proto::JSON => match serde_json::from_slice(&body) {
                        Ok(FromServer::Reply { id, reply }) => {
                            if let Some(to) = lock(&waits).as_mut().and_then(|w| w.remove(&id)) {
                                let _ = to.send(reply);
                            }
                            continue;
                        }
                        Ok(FromServer::Event { event }) => Incoming::Event(event),
                        // A newer server may tell of things that this client does not know.
                        Err(_) => continue,
                    },
                    proto::DATA | proto::SCREEN => {
                        let Some((id, data)) = proto::split_session(&body) else { break };
                        if kind == proto::DATA {
                            Incoming::Output(id, data.to_vec())
                        } else {
                            let Some((cols, rows, data)) = proto::split_screen(data) else { break };
                            Incoming::Screen(id, Size::new(cols, rows), data.to_vec())
                        }
                    }
                    _ => continue,
                };
                if tell.send(next).is_err() {
                    break;
                }
            }
            // Whoever waits for a reply gets an error at once.
            lock(&waits).take();
            let _ = tell.send(Incoming::Lost);
        });
        let client = Client { to: Arc::new(Mutex::new(Box::new(to))), waiting, next: Arc::new(AtomicU64::new(1)) };
        client.call(Request::Hello { version: proto::VERSION })?;
        Ok((client, incoming))
    }

    #[cfg(unix)]
    pub fn local(home: &std::path::Path) -> Result<(Self, Receiver<Incoming>)> {
        let stream = std::os::unix::net::UnixStream::connect(crate::server::socket(home))?;
        Client::new(stream.try_clone()?, stream)
    }

    /// Sends a request and waits for the reply.
    pub fn call(&self, request: Request) -> Result<Reply> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (to, reply) = channel();
        lock(&self.waiting).as_mut().map_or_else(|| err("the server is gone"), |w| Ok(w.insert(id, to)))?;
        proto::write_frame(&mut *lock(&self.to), &proto::json_frame(&Call { id, request }))?;
        let got = reply.recv_timeout(PATIENCE);
        if got.is_err()
            && let Some(w) = lock(&self.waiting).as_mut()
        {
            w.remove(&id);
        }
        match got.map_err(|_| Error("the server did not answer".into()))? {
            Reply::Error(text) => Err(Error(text)),
            other => Ok(other),
        }
    }

    pub fn typed(&self, session: u32, data: &[u8]) -> Result<()> {
        Ok(proto::write_frame(&mut *lock(&self.to), &proto::session_frame(proto::DATA, session, data))?)
    }
}
