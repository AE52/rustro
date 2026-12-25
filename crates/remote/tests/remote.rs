//! A device elsewhere, from pairing to being removed.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use rustro_core::proto::{self, Call, FromServer, Remote, Reply, Request};
use rustro_core::server::{Access, Hub};
use rustro_remote::Running;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Message, WebSocket, client};

struct Setup {
    _dir: tempfile::TempDir,
    hub: Arc<Hub>,
    running: Running,
}

fn setup() -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::new(&dir.path().join("home"), || {}).unwrap();
    let running = rustro_remote::start(hub.clone(), &Remote { port: 0, hosts: vec!["box.example.net".into()] }).unwrap();
    Setup { _dir: dir, hub, running }
}

fn connect(to: SocketAddr) -> TcpStream {
    let s = TcpStream::connect(to).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    s
}

/// The status and all of the answer.
fn ask(to: SocketAddr, request: &str, host: &str, more: &str, body: &str) -> (u16, String) {
    let mut s = connect(to);
    write!(s, "{request} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n{more}\r\n{body}", body.len()).unwrap();
    let mut text = String::new();
    s.read_to_string(&mut text).unwrap();
    (text[9..12].parse().unwrap(), text)
}

fn pair(to: SocketAddr, host: &str, origin: &str, code: &str) -> (u16, String) {
    let more = format!("Origin: {origin}\r\nContent-Type: application/json\r\n");
    ask(to, "POST /pair", host, &more, &format!(r#"{{"code":"{code}","name":"Phone"}}"#))
}

fn cookie(answer: &str) -> String {
    answer.split_once("rustro=").unwrap().1.split(';').next().unwrap().to_owned()
}

type Socket = WebSocket<TcpStream>;

fn open(to: SocketAddr, host: &str, origin: &str, key: &str) -> Result<Socket, u16> {
    let mut request = format!("ws://{host}/ws").into_client_request().unwrap();
    request.headers_mut().insert("Origin", origin.parse().unwrap());
    request.headers_mut().insert("Cookie", format!("a=b; rustro={key}").parse().unwrap());
    client(request, connect(to)).map(|(s, _)| s).map_err(|e| match e {
        tokio_tungstenite::tungstenite::HandshakeError::Failure(tokio_tungstenite::tungstenite::Error::Http(r)) => r.status().as_u16(),
        other => panic!("{other}"),
    })
}

fn call(s: &mut Socket, request: Request) -> Reply {
    s.send(Message::Binary(proto::json_frame(&Call { id: 9, request }).into())).unwrap();
    loop {
        if let Message::Binary(data) = s.read().unwrap()
            && let Ok(FromServer::Reply { id: 9, reply }) = serde_json::from_slice(&data[5..])
        {
            return reply;
        }
    }
}

#[test]
fn a_device_is_paired_connects_and_is_removed() {
    let s = setup();
    let (to, host) = (s.running.address, format!("localhost:{}", s.running.address.port()));
    let origin = format!("http://{host}");
    let code = s.hub.devices.new_code(Access::Look).unwrap();
    let (status, answer) = pair(to, &host, &origin, &code);
    assert_eq!(status, 200, "{answer}");
    assert!(answer.contains("HttpOnly; SameSite=Strict") && !answer.contains("Secure"));
    assert_eq!(pair(to, &host, &origin, &code).0, 403, "a code works once");
    let key = cookie(&answer);
    assert_eq!(ask(to, "GET /me", &host, &format!("Cookie: rustro={key}\r\n"), "").0, 200);

    let mut socket = open(to, &host, &origin, &key).unwrap();
    assert!(matches!(call(&mut socket, Request::Watch), Reply::State(_)));
    assert!(matches!(call(&mut socket, Request::Shutdown), Reply::Error(_)));
    assert!(matches!(call(&mut socket, Request::NewCode { access: Access::Full }), Reply::Error(_)), "a device cannot let others in");

    s.hub.devices.remove(1).unwrap();
    while socket.read().is_ok() {}
    assert_eq!(open(to, &host, &origin, &key).err(), Some(401));
    assert_eq!(ask(to, "GET /me", &host, &format!("Cookie: rustro={key}\r\n"), "").0, 401);
}

#[test]
fn other_pages_and_names_are_refused() {
    let s = setup();
    let (to, port) = (s.running.address, s.running.address.port());
    let host = format!("localhost:{port}");
    let code = s.hub.devices.new_code(Access::Full).unwrap();
    assert_eq!(pair(to, &host, "https://evil.example", &code).0, 403);
    assert_eq!(pair(to, &format!("evil.example:{port}"), &format!("http://evil.example:{port}"), &code).0, 403);
    assert_eq!(pair(to, &host, "null", &code).0, 403);
    // Through the tunnel, with HTTPS.
    let (status, answer) = pair(to, "box.example.net", "https://box.example.net", &code);
    assert_eq!(status, 200, "none of these used the code up");
    assert!(answer.contains("; Secure"));
    let key = cookie(&answer);
    assert_eq!(open(to, &host, "https://evil.example", &key).err(), Some(403));
    assert_eq!(open(to, &host, &format!("http://{host}"), "wrong").err(), Some(401));
    assert!(open(to, "box.example.net", "https://box.example.net", &key).is_ok());
    assert_eq!(ask(to, "GET /me", "evil.example", &format!("Cookie: rustro={key}\r\n"), "").0, 401);
}

#[test]
fn it_is_off_at_first_and_can_be_turned_off_again() {
    let dir = tempfile::tempdir().unwrap();
    let hub = Hub::new(dir.path(), || {}).unwrap();
    let set = rustro_remote::switch(&hub);
    // A port that was free a moment ago.
    let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let reached = || TcpStream::connect(("127.0.0.1", port)).is_ok();
    assert!(!reached());
    set(Some(&Remote { port, hosts: vec![] })).unwrap();
    assert!(reached());
    set(Some(&Remote { port, hosts: vec!["again".into()] })).unwrap();
    assert!(reached());
    set(None).unwrap();
    assert!(!reached());
}
