//! The way in for devices elsewhere: a web server on this machine only, which the user's own tunnel or VPN makes
//! reachable. A device is paired once with a code, then has a key in a cookie that scripts cannot read. What it sends
//! goes through the same `Hub::connect` as everything else, with the access that its code was made for.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use rustro_core::proto::{self, Remote};
use rustro_core::server::{Hub, Switch};
use rustro_core::{Error, Result, lock};
use serde::Deserialize;
use tokio::sync::{Notify, mpsc, oneshot};

const COOKIE: &str = "rustro";
const PING: Duration = Duration::from_secs(25);
/// A device that is silent for so long is gone; it answers pings.
const SILENCE: Duration = Duration::from_secs(70);

struct Shared {
    hub: Arc<Hub>,
    hosts: Vec<String>,
}

type App = State<Arc<Shared>>;

/// Ends the server when it is dropped.
pub struct Running {
    pub address: SocketAddr,
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// For `Hub::use_remote`.
pub fn switch(hub: &Arc<Hub>) -> Switch {
    let hub: Weak<Hub> = Arc::downgrade(hub);
    let running: Mutex<Option<Running>> = Mutex::new(None);
    Box::new(move |remote| {
        let mut running = lock(&running);
        // First: the new one may want the same port.
        *running = None;
        if let (Some(remote), Some(hub)) = (remote, hub.upgrade()) {
            *running = Some(start(hub, remote)?);
        }
        Ok(())
    })
}

pub fn start(hub: Arc<Hub>, remote: &Remote) -> Result<Running> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let listener = runtime
        .block_on(tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, remote.port)))
        .map_err(|e| Error(format!("port {} cannot be used: {e}", remote.port)))?;
    let address = listener.local_addr()?;
    let hosts = ["localhost", "127.0.0.1"].into_iter().map(String::from).chain(remote.hosts.iter().map(|h| h.to_lowercase())).collect();
    let app = Router::new()
        .route("/", get(|| async { file("text/html; charset=utf-8", include_str!("../panel/index.html")) }))
        .route("/panel.js", get(|| async { file(SCRIPT, include_str!("../panel/panel.js")) }))
        .route("/panel.css", get(|| async { file(STYLE, include_str!("../panel/panel.css")) }))
        .route("/xterm.js", get(|| async { file(SCRIPT, include_str!("../panel/vendor/xterm.js")) }))
        .route("/fit.js", get(|| async { file(SCRIPT, include_str!("../panel/vendor/addon-fit.js")) }))
        .route("/xterm.css", get(|| async { file(STYLE, include_str!("../panel/vendor/xterm.css")) }))
        .route("/pair", post(pair))
        .route("/me", get(me))
        .route("/ws", get(ws))
        .layer(DefaultBodyLimit::max(4096))
        .with_state(Arc::new(Shared { hub, hosts }));
    let (stop, stopped) = oneshot::channel::<()>();
    let thread = std::thread::Builder::new().name("remote".into()).spawn(move || {
        runtime.block_on(async {
            tokio::select! {
                _ = axum::serve(listener, app) => {}
                _ = stopped => {}
            }
        });
        // Connections that are open end here.
        runtime.shutdown_background();
    })?;
    Ok(Running { address, stop: Some(stop), thread: Some(thread) })
}

const SCRIPT: &str = "text/javascript; charset=utf-8";
const STYLE: &str = "text/css; charset=utf-8";
/// Everything comes from here. The terminal writes style sheets of its own; scripts only come as files.
const POLICY: &str = "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data:; \
     base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

/// The files hold nothing secret, so they are given to anybody who gets here.
fn file(kind: &'static str, text: &'static str) -> Response {
    let headers = [
        (header::CONTENT_TYPE, kind),
        (header::CONTENT_SECURITY_POLICY, POLICY),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-cache"),
    ];
    (headers, text).into_response()
}

fn refuse(status: StatusCode, text: &str) -> Response {
    (status, Json(serde_json::json!({ "error": text }))).into_response()
}

fn header(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    // One that comes twice may mean something else to a proxy.
    let mut all = headers.get_all(name).iter();
    all.next().filter(|_| all.next().is_none())?.to_str().ok()
}

impl Shared {
    /// The name this machine was called by. One that is not expected is refused: a page elsewhere could have pointed its
    /// own name here.
    fn host<'a>(&self, headers: &'a HeaderMap) -> Option<&'a str> {
        let host = header(headers, header::HOST)?;
        let name = host.rsplit_once(':').filter(|(_, port)| port.bytes().all(|b| b.is_ascii_digit())).map_or(host, |(n, _)| n);
        self.hosts.iter().any(|h| h.eq_ignore_ascii_case(name)).then_some(host)
    }

    /// Whether the request comes from a page of this server itself.
    fn own_page(&self, headers: &HeaderMap) -> bool {
        let (Some(host), Some(origin)) = (self.host(headers), header(headers, header::ORIGIN)) else { return false };
        origin.split_once("://").is_some_and(|(scheme, rest)| matches!(scheme, "http" | "https") && rest.eq_ignore_ascii_case(host))
    }
}

fn key(headers: &HeaderMap) -> Option<&str> {
    header(headers, header::COOKIE)?.split(';').find_map(|c| c.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

#[derive(Deserialize)]
struct Pair {
    code: String,
    #[serde(default)]
    name: String,
}

async fn pair(State(shared): App, headers: HeaderMap, Json(asked): Json<Pair>) -> Response {
    if !shared.own_page(&headers) {
        return refuse(StatusCode::FORBIDDEN, "this address is not allowed");
    }
    match shared.hub.devices.pair(&asked.code, &asked.name) {
        Ok((device, key)) => {
            // Only this machine itself is reached without HTTPS.
            let near = shared.host(&headers).is_some_and(|h| h.starts_with("localhost") || h.starts_with("127.0.0.1"));
            let secure = if near { "" } else { "; Secure" };
            let cookie = format!("{COOKIE}={key}; Path=/; Max-Age=31536000; HttpOnly; SameSite=Strict{secure}");
            let mut response = Json(device).into_response();
            response.headers_mut().insert(header::SET_COOKIE, HeaderValue::from_str(&cookie).expect("a key is letters and digits"));
            response
        }
        Err(e) => refuse(StatusCode::FORBIDDEN, &e.0),
    }
}

async fn me(State(shared): App, headers: HeaderMap) -> Response {
    match shared.host(&headers).and_then(|_| shared.hub.devices.of_key(key(&headers)?)) {
        Some(device) => Json(device).into_response(),
        None => refuse(StatusCode::UNAUTHORIZED, "this device is not paired"),
    }
}

async fn ws(State(shared): App, headers: HeaderMap, upgrade: WebSocketUpgrade) -> Response {
    if !shared.own_page(&headers) {
        return refuse(StatusCode::FORBIDDEN, "this address is not allowed");
    }
    let Some(key) = key(&headers).filter(|k| shared.hub.devices.of_key(k).is_some()).map(str::to_owned) else {
        return refuse(StatusCode::UNAUTHORIZED, "this device is not paired");
    };
    let limit = proto::MAX_CLIENT_FRAME + 5;
    upgrade.max_message_size(limit).max_frame_size(limit).on_upgrade(move |socket| serve(shared.hub.clone(), key, socket))
}

/// Hands messages to the hub as a stream of bytes.
struct FromDevice {
    messages: mpsc::Receiver<Bytes>,
    rest: Bytes,
}

impl Read for FromDevice {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        while self.rest.is_empty() {
            match self.messages.blocking_recv() {
                Some(next) => self.rest = next,
                None => return Ok(0),
            }
        }
        let n = to.len().min(self.rest.len());
        to[..n].copy_from_slice(&self.rest.split_to(n));
        Ok(n)
    }
}

/// The hub writes a whole frame at once; each becomes a message. It waits when the device is slow.
struct ToDevice(mpsc::Sender<Vec<u8>>);

impl Write for ToDevice {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.blocking_send(data.to_vec()).map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

async fn serve(hub: Arc<Hub>, key: String, socket: WebSocket) {
    let removed = Arc::new(Notify::new());
    let cut = removed.clone();
    // Looked up again: the device may have been removed since the request came.
    let Some((device, _open)) = hub.devices.enter(&key, Arc::new(move || cut.notify_one())) else { return };
    let (to_hub, messages) = mpsc::channel(16);
    let (from_hub, mut frames) = mpsc::channel(16);
    std::thread::spawn(move || hub.connect(FromDevice { messages, rest: Bytes::new() }, ToDevice(from_hub), device.access));
    let (mut sink, mut stream) = socket.split();
    let incoming = async {
        while let Ok(Some(Ok(message))) = tokio::time::timeout(SILENCE, stream.next()).await {
            match message {
                Message::Binary(data) => {
                    if to_hub.send(data).await.is_err() {
                        break;
                    }
                }
                Message::Ping(_) | Message::Pong(_) => {}
                Message::Text(_) | Message::Close(_) => break,
            }
        }
    };
    let outgoing = async {
        let mut ping = tokio::time::interval(PING);
        loop {
            let message = tokio::select! {
                frame = frames.recv() => match frame {
                    Some(frame) => Message::Binary(frame.into()),
                    None => break,
                },
                _ = ping.tick() => Message::Ping(Bytes::new()),
            };
            if sink.send(message).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {
        _ = removed.notified() => {}
        _ = incoming => {}
        _ = outgoing => {}
    }
}
