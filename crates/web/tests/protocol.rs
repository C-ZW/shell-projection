//! The web server's wire protocol, driven over raw TCP against an in-process
//! server on port 0 (no browser). Each test has its own data directory.
use serde_json::{Value, json};
use shell_projection_service::{
    Event, Host, Prompt,
    lock::{FrontEnd, FrontEndLock},
};
use shell_projection_web::{Handle, Limits, Server, ServerConfig};
use std::{
    io::{Read, Write},
    net::TcpStream,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

// ---------------------------------------------------------------- fixtures

struct Directory(PathBuf);
impl Directory {
    fn new(name: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path =
            std::env::temp_dir().join(format!("sp-web-{name}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}
impl Drop for Directory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct TestServer {
    runtime: tokio::runtime::Runtime,
    handle: Handle,
    port: u16,
    token: String,
    run: Option<tokio::task::JoinHandle<i32>>,
    data_dir: PathBuf,
    dir: Directory,
}
impl TestServer {
    fn start(name: &str) -> Self {
        Self::with(name, Limits::default())
    }
    fn with(name: &str, limits: Limits) -> Self {
        Self::build(name, limits, false)
    }
    /// A server of a UI test run (`SHELL_PROJECTION_SMOKE`), its test root at `root()`.
    #[cfg(debug_assertions)]
    fn smoke(name: &str) -> Self {
        Self::build(name, Limits::default(), true)
    }
    #[cfg(debug_assertions)]
    fn root(&self) -> PathBuf {
        self.dir.0.join("root")
    }
    #[cfg_attr(not(debug_assertions), allow(unused_variables))]
    fn build(name: &str, limits: Limits, smoke: bool) -> Self {
        let dir = Directory::new(name);
        let data_dir = dir.0.join("profile");
        let test_root = smoke.then(|| dir.0.join("root"));
        if let Some(root) = &test_root {
            std::fs::create_dir_all(root).unwrap();
        }
        let runtime = shell_projection_web::runtime().unwrap();
        let server = runtime
            .block_on(Server::bind(ServerConfig {
                port: 0,
                data_dir: data_dir.clone(),
                app_dir_override: Some(dir.0.join("apps").into()),
                #[cfg(debug_assertions)]
                test_root,
                limits,
            }))
            .unwrap();
        let port = server.port();
        let url = server.url();
        let prefix = format!("http://127.0.0.1:{port}/#token=");
        assert!(url.starts_with(&prefix), "{url}");
        let token = url[prefix.len()..].to_owned();
        let handle = server.handle();
        let run = Some(runtime.spawn(server.run()));
        Self {
            runtime,
            handle,
            port,
            token,
            run,
            data_dir,
            dir,
        }
    }
    /// Ask the server to exit and wait for its exit code.
    fn exit(&mut self) -> i32 {
        self.handle.request_exit();
        self.wait_exit()
    }
    fn wait_exit(&mut self) -> i32 {
        let run = self.run.take().expect("server already stopped");
        self.runtime
            .block_on(async { tokio::time::timeout(Duration::from_secs(20), run).await })
            .expect("server did not exit")
            .unwrap()
    }
    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }
    fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
    fn http(&self, request: &str) -> HttpReply {
        http(self.port, request)
    }
    fn get(&self, path: &str) -> HttpReply {
        self.http(&format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            self.host()
        ))
    }
    fn socket(&self) -> Ws {
        Ws::open(self.port, &self.origin()).expect("upgrade")
    }
    /// An authenticated socket (hello received).
    fn page(&self) -> Ws {
        let mut ws = self.socket();
        let hello = ws.auth(&self.token);
        assert_eq!(hello["type"], "hello");
        ws
    }
    /// An authenticated socket holding the lease.
    fn controller(&self) -> Ws {
        let mut ws = self.page();
        assert!(ws.claim(), "claim refused");
        ws
    }
}
impl Drop for TestServer {
    fn drop(&mut self) {
        if self.run.is_some() && !std::thread::panicking() {
            assert_eq!(self.exit(), 0);
        }
    }
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !condition() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

// ------------------------------------------------------------- raw HTTP

#[derive(Debug)]
struct HttpReply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}
impl HttpReply {
    fn header(&self, name: &str) -> Option<&str> {
        let mut values = self
            .headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str());
        let first = values.next();
        assert!(values.next().is_none(), "duplicate {name} header");
        first
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    fn assert_no_cors(&self) {
        for (name, _) in &self.headers {
            assert!(
                !name.to_ascii_lowercase().starts_with("access-control-"),
                "CORS header {name}"
            );
        }
    }
}

fn split_head(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
}

fn parse_head(head: &[u8]) -> (u16, Vec<(String, String)>) {
    let head = String::from_utf8_lossy(head);
    let mut lines = head.split("\r\n");
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter(|l| !l.is_empty())
        .map(|l| {
            let (n, v) = l.split_once(':').unwrap();
            (n.trim().to_owned(), v.trim().to_owned())
        })
        .collect();
    (status, headers)
}

/// One request on a fresh connection; the reply is read to EOF (or the end of
/// its Content-Length).
fn http(port: u16, request: &str) -> HttpReply {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(request.as_bytes()).unwrap();
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 65536];
    loop {
        if let Some(end) = split_head(&bytes) {
            let (_, headers) = parse_head(&bytes[..end]);
            let length = headers
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
                .map(|(_, v)| v.parse::<usize>().unwrap());
            if length.is_some_and(|l| bytes.len() >= end + l) {
                break;
            }
        }
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => break,
            Err(e) => panic!("read: {e}"),
        }
    }
    let end = split_head(&bytes).expect("no response head");
    let (status, headers) = parse_head(&bytes[..end]);
    HttpReply {
        status,
        headers,
        body: bytes[end..].to_vec(),
    }
}

// --------------------------------------------------------- raw WebSocket

struct Ws {
    stream: TcpStream,
    buffer: Vec<u8>,
}

enum Frame {
    Text(String),
    Ping,
    Pong,
    Close(Option<u16>),
}

impl Ws {
    fn handshake(port: u16, headers: &str) -> Result<Ws, HttpReply> {
        let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .write_all(
                format!(
                    "GET /ws HTTP/1.1\r\n{headers}Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n"
                )
                .as_bytes(),
            )
            .unwrap();
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 4096];
        let end = loop {
            if let Some(end) = split_head(&bytes) {
                break end;
            }
            let n = stream.read(&mut chunk).unwrap();
            assert!(n > 0, "closed during handshake");
            bytes.extend_from_slice(&chunk[..n]);
        };
        let (status, response_headers) = parse_head(&bytes[..end]);
        if status != 101 {
            return Err(http_rest(
                stream,
                status,
                response_headers,
                bytes[end..].to_vec(),
            ));
        }
        let accept = response_headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case("sec-websocket-accept"))
            .map(|(_, v)| v.clone());
        assert_eq!(accept.as_deref(), Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo="));
        Ok(Ws {
            stream,
            buffer: bytes[end..].to_vec(),
        })
    }
    fn open(port: u16, origin: &str) -> Result<Ws, HttpReply> {
        Self::handshake(
            port,
            &format!("Host: 127.0.0.1:{port}\r\nOrigin: {origin}\r\n"),
        )
    }
    fn send_frame(&mut self, opcode: u8, payload: &[u8]) {
        let mask = [0x37, 0xfa, 0x21, 0x3d];
        let mut frame = vec![0x80 | opcode];
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | len as u8);
        } else if len <= 0xffff {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream.write_all(&frame).unwrap();
    }
    fn send(&mut self, message: &Value) {
        self.send_frame(0x1, message.to_string().as_bytes());
    }
    fn fill(&mut self, n: usize) -> bool {
        let mut chunk = [0u8; 65536];
        while self.buffer.len() < n {
            match self.stream.read(&mut chunk) {
                Ok(0) => return false,
                Ok(k) => self.buffer.extend_from_slice(&chunk[..k]),
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => return false,
                Err(e) => panic!("read: {e}"),
            }
        }
        true
    }
    /// The next frame; `None` at EOF.
    fn frame(&mut self) -> Option<Frame> {
        if !self.fill(2) {
            return None;
        }
        let opcode = self.buffer[0] & 0x0f;
        assert_eq!(
            self.buffer[0] & 0x80,
            0x80,
            "server frames are not fragmented"
        );
        assert_eq!(self.buffer[1] & 0x80, 0, "server frames are not masked");
        let (header, len) = match self.buffer[1] & 0x7f {
            126 => {
                assert!(self.fill(4));
                (
                    4,
                    u16::from_be_bytes([self.buffer[2], self.buffer[3]]) as usize,
                )
            }
            127 => {
                assert!(self.fill(10));
                let mut b = [0u8; 8];
                b.copy_from_slice(&self.buffer[2..10]);
                (10, u64::from_be_bytes(b) as usize)
            }
            n => (2, n as usize),
        };
        assert!(self.fill(header + len), "EOF inside a frame");
        let payload: Vec<u8> = self.buffer.drain(..header + len).skip(header).collect();
        Some(match opcode {
            0x1 => Frame::Text(String::from_utf8(payload).unwrap()),
            0x8 => Frame::Close(
                (payload.len() >= 2).then(|| u16::from_be_bytes([payload[0], payload[1]])),
            ),
            0x9 => Frame::Ping,
            0xA => Frame::Pong,
            other => panic!("unexpected opcode {other}"),
        })
    }
    /// The next JSON message (pings are answered and skipped).
    fn recv(&mut self) -> Value {
        loop {
            match self.frame() {
                Some(Frame::Text(text)) => return serde_json::from_str(&text).unwrap(),
                Some(Frame::Ping) => self.send_frame(0xA, b""),
                Some(Frame::Pong) => {}
                Some(Frame::Close(code)) => panic!("closed with {code:?}"),
                None => panic!("EOF"),
            }
        }
    }
    /// The next message that is not an event.
    fn recv_reply(&mut self) -> Value {
        loop {
            let message = self.recv();
            if message["type"] != "event" {
                return message;
            }
        }
    }
    /// Reads until the server closes; its close code (`None` without a close frame).
    fn closed(&mut self) -> Option<u16> {
        loop {
            match self.frame() {
                Some(Frame::Close(code)) => return code,
                Some(_) => {}
                None => return None,
            }
        }
    }
    fn auth(&mut self, token: &str) -> Value {
        self.send(&json!({"type":"auth","token":token}));
        self.recv()
    }
    fn claim(&mut self) -> bool {
        self.send(&json!({"type":"claim"}));
        let reply = self.recv_reply();
        assert_eq!(reply["type"], "claim");
        if reply["ok"] == true {
            assert_eq!(reply, json!({"type":"claim","ok":true}));
            true
        } else {
            assert_eq!(reply, json!({"type":"claim","ok":false,"reason":"in-use"}));
            false
        }
    }
    /// Send a request and wait for its response (events in between are skipped).
    fn request(&mut self, id: u64, command: &str, payload: Value) -> Value {
        self.send(&json!({"type":"request","id":id,"command":command,"payload":payload}));
        loop {
            let message = self.recv_reply();
            if message["type"] == "response" && message["id"] == id {
                return message;
            }
        }
    }
    fn ok(&mut self, id: u64, command: &str, payload: Value) -> Value {
        let response = self.request(id, command, payload);
        assert_eq!(response["ok"], true, "{command}: {response}");
        response["result"].clone()
    }
    fn error(&mut self, id: u64, command: &str, payload: Value) -> Value {
        let response = self.request(id, command, payload);
        assert_eq!(response["ok"], false, "{command}: {response}");
        response["error"].clone()
    }
}

fn http_rest(
    mut stream: TcpStream,
    status: u16,
    headers: Vec<(String, String)>,
    mut body: Vec<u8>,
) -> HttpReply {
    let length = headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.parse::<usize>().unwrap())
        .unwrap_or(0);
    let mut chunk = [0u8; 4096];
    while body.len() < length {
        let n = stream.read(&mut chunk).unwrap();
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    HttpReply {
        status,
        headers,
        body,
    }
}

// ------------------------------------------------------------------ HTTP

#[test]
fn host_must_be_exactly_the_loopback_address_and_port() {
    let server = TestServer::start("host");
    let port = server.port;
    for host in [
        format!("localhost:{port}"),
        format!("127.0.0.1:{}", port.wrapping_add(1)),
        "127.0.0.1".to_owned(),
        format!("[::1]:{port}"),
        format!("127.0.0.1:{port}."),
    ] {
        let reply = server.http(&format!(
            "GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
        ));
        assert_eq!(reply.status, 421, "{host}");
        reply.assert_no_cors();
    }
    let missing = server.http("GET / HTTP/1.1\r\nConnection: close\r\n\r\n");
    assert_eq!(missing.status, 421);
    let duplicate = server.http(&format!(
        "GET / HTTP/1.1\r\nHost: {0}\r\nHost: {0}\r\nConnection: close\r\n\r\n",
        server.host()
    ));
    assert_eq!(duplicate.status, 421);
    // The WebSocket endpoint applies the same rule.
    let reply = Ws::handshake(
        port,
        &format!("Host: localhost:{port}\r\nOrigin: http://localhost:{port}\r\n"),
    )
    .err()
    .expect("refused");
    assert_eq!(reply.status, 421);
    let ok = server.get("/");
    assert!(matches!(ok.status, 200 | 503), "{}", ok.status);
}

#[test]
fn absolute_form_and_authority_form_targets_are_refused() {
    let server = TestServer::start("absolute");
    let host = server.host();
    for target in [
        format!("GET http://{host}/ HTTP/1.1"),
        "GET http://evil.example/ HTTP/1.1".to_owned(),
        format!("CONNECT {host} HTTP/1.1"),
    ] {
        let reply = server.http(&format!(
            "{target}\r\nHost: {host}\r\nConnection: close\r\n\r\n"
        ));
        assert_eq!(reply.status, 400, "{target}");
        reply.assert_no_cors();
    }
}

#[test]
fn slow_request_headers_are_cut_off() {
    let server = TestServer::with(
        "header-timeout",
        Limits {
            header_timeout: Duration::from_millis(300),
            ..Limits::default()
        },
    );
    assert_eq!(Limits::default().header_timeout, Duration::from_secs(5));
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let started = Instant::now();
    stream
        .write_all(format!("GET / HTTP/1.1\r\nHost: {}\r\n", server.host()).as_bytes())
        .unwrap();
    let mut rest = Vec::new();
    // The server closes (possibly after a 408) instead of waiting for the rest.
    let _ = stream.read_to_end(&mut rest);
    assert!(started.elapsed() < Duration::from_secs(4), "not cut off");
    assert!(rest.is_empty() || rest.starts_with(b"HTTP/1.1 408"));
}

#[test]
fn connections_past_the_budget_are_closed_at_accept() {
    let server = TestServer::with(
        "conn-budget",
        Limits {
            max_connections: 3,
            ..Limits::default()
        },
    );
    assert_eq!(Limits::default().max_connections, 128);
    // Idle sockets that never send a request hold the budget.
    let idle: Vec<TcpStream> = (0..3)
        .map(|_| TcpStream::connect(("127.0.0.1", server.port)).unwrap())
        .collect();
    std::thread::sleep(Duration::from_millis(200));
    let mut extra = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    extra
        .set_read_timeout(Some(Duration::from_secs(2)))
        .unwrap();
    let mut rest = Vec::new();
    // Closed at once: EOF (or a reset), not a read timeout.
    match extra.read_to_end(&mut rest) {
        Ok(_) => assert!(rest.is_empty()),
        Err(error) => assert_ne!(error.kind(), std::io::ErrorKind::WouldBlock, "{error}"),
    }
    // Ending a connection releases its slot.
    drop(idle);
    let started = Instant::now();
    loop {
        let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let _ = stream.write_all(
            format!(
                "GET / HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
                server.host()
            )
            .as_bytes(),
        );
        let mut reply = Vec::new();
        let _ = stream.read_to_end(&mut reply);
        if reply.starts_with(b"HTTP/1.1 ") {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "slot not released"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn ui_documents_carry_the_security_headers_and_never_cors() {
    let server = TestServer::start("headers");
    let reply = server.get("/");
    let csp = reply.header("content-security-policy").unwrap().to_owned();
    assert_eq!(
        csp,
        format!(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; frame-src 'self'; connect-src 'self' ws://127.0.0.1:{}; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
            server.port
        )
    );
    assert_eq!(reply.header("x-frame-options"), Some("DENY"));
    assert_eq!(reply.header("x-content-type-options"), Some("nosniff"));
    assert_eq!(reply.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(reply.header("cache-control"), Some("no-store"));
    reply.assert_no_cors();
    // A cross-origin preflight gets no CORS answer either.
    let preflight = server.http(&format!(
        "OPTIONS / HTTP/1.1\r\nHost: {}\r\nOrigin: http://evil.example\r\nAccess-Control-Request-Method: GET\r\nConnection: close\r\n\r\n",
        server.host()
    ));
    assert_eq!(preflight.status, 405);
    preflight.assert_no_cors();
    let post = server.http(&format!(
        "POST /ws HTTP/1.1\r\nHost: {}\r\nOrigin: {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        server.host(),
        server.origin()
    ));
    assert_eq!(post.status, 405);
}

#[test]
fn index_loads_the_transport_before_the_bridge() {
    let server = TestServer::start("index");
    let reply = server.get("/");
    if !shell_projection_web::ui_embedded() {
        // Built with an empty dist-web (the lint gate): say how to fix it.
        assert_eq!(reply.status, 503);
        assert!(reply.text().contains("npm run build:frontend"));
        assert_eq!(server.get("/transport-web.js").status, 503);
        return;
    }
    assert_eq!(reply.status, 200);
    assert_eq!(
        reply.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    let html = reply.text();
    assert_eq!(
        html.matches(
            r#"<script src="transport-web.js"></script><script src="bridge.js"></script>"#
        )
        .count(),
        1
    );
    let order: Vec<_> = [
        "vendor/xterm.js",
        "i18n.js",
        "error-i18n.js",
        "transport-web.js",
        "bridge.js",
        "app.js",
    ]
    .iter()
    .map(|name| html.find(&format!("src=\"{name}\"")).unwrap_or(usize::MAX))
    .collect();
    assert!(order.windows(2).all(|w| w[0] < w[1]), "{order:?}");
    let transport = server.get("/transport-web.js");
    assert_eq!(transport.status, 200);
    assert_eq!(
        transport.header("content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert_eq!(
        transport.body,
        std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../src/renderer/transport-web.js")
        )
        .unwrap()
    );
    assert_eq!(server.get("/bridge.js").status, 200);
    assert_eq!(server.get("/vendor/xterm.js").status, 200);
    assert_eq!(server.get("/missing.js").status, 404);
    assert_eq!(server.get("/../Cargo.toml").status, 404);
    assert_eq!(server.get("/%2e%2e/Cargo.toml").status, 404);
    let head = server.http(&format!(
        "HEAD /bridge.js HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
        server.host()
    ));
    assert_eq!(head.status, 200);
    assert!(head.body.is_empty());
}

// ----------------------------------------------------- socket admission

#[test]
fn the_socket_needs_the_exact_origin() {
    let server = TestServer::start("origin");
    let port = server.port;
    let host = server.host();
    for origin_lines in [
        String::new(),
        "Origin: null\r\n".to_owned(),
        format!("Origin: http://localhost:{port}\r\n"),
        format!("Origin: http://127.0.0.1:{}\r\n", port.wrapping_add(1)),
        format!("Origin: https://127.0.0.1:{port}\r\n"),
        format!("Origin: http://127.0.0.1:{port}/\r\n"),
        format!("Origin: http://127.0.0.1:{port}\r\nOrigin: http://127.0.0.1:{port}\r\n"),
        "Origin: http://evil.example\r\n".to_owned(),
    ] {
        let reply = Ws::handshake(port, &format!("Host: {host}\r\n{origin_lines}"))
            .err()
            .unwrap_or_else(|| panic!("accepted {origin_lines:?}"));
        assert_eq!(reply.status, 403, "{origin_lines:?}");
        reply.assert_no_cors();
    }
}

#[test]
fn a_wrong_or_missing_token_closes_with_4401() {
    let server = TestServer::with(
        "token",
        Limits {
            auth_timeout: Duration::from_millis(500),
            ..Limits::default()
        },
    );
    assert_eq!(Limits::default().auth_timeout, Duration::from_secs(5));
    let mut wrong = server.socket();
    wrong.send(&json!({"type":"auth","token":"0".repeat(43)}));
    assert_eq!(wrong.closed(), Some(4401));
    let mut not_auth = server.socket();
    not_auth.send(&json!({"type":"claim"}));
    assert_eq!(not_auth.closed(), Some(4401));
    let mut garbage = server.socket();
    garbage.send_frame(0x1, b"not json");
    assert_eq!(garbage.closed(), Some(4401));
    // Silence: closed once the authentication deadline passes.
    let started = Instant::now();
    let mut silent = server.socket();
    assert_eq!(silent.closed(), Some(4401));
    assert!(started.elapsed() >= Duration::from_millis(400));
    // The right token still works after failures.
    let mut good = server.socket();
    assert_eq!(good.auth(&server.token)["type"], "hello");
}

#[test]
fn hello_reports_the_platform_capabilities() {
    let server = TestServer::start("hello");
    let mut ws = server.socket();
    let native = cfg!(target_os = "macos");
    assert_eq!(
        ws.auth(&server.token),
        json!({"type":"hello","protocol":1,"platform":std::env::consts::OS,
               "localTools":native,"externalEditor":native,"revealInFinder":native})
    );
}

#[test]
fn malformed_or_unexpected_messages_close_with_4400() {
    let server = TestServer::start("malformed");
    for message in [
        "not json".to_owned(),
        json!({"type":"bogus"}).to_string(),
        json!({"type":"auth","token":server.token}).to_string(),
        json!({"type":"request","id":0,"command":"profiles","payload":null}).to_string(),
        json!({"type":"request","id":9007199254740992u64,"command":"profiles","payload":null})
            .to_string(),
        json!({"type":"request","id":1,"payload":null}).to_string(),
        json!({"type":"prompt-reply","id":1,"approved":"yes"}).to_string(),
    ] {
        let mut ws = server.page();
        ws.send_frame(0x1, message.as_bytes());
        assert_eq!(ws.closed(), Some(4400), "{message}");
    }
    // Binary frames are not part of the protocol.
    let mut ws = server.page();
    ws.send_frame(0x2, b"\x00");
    assert_eq!(ws.closed(), Some(1003));
}

#[test]
fn the_server_pings_a_silent_page() {
    let server = TestServer::with(
        "ping",
        Limits {
            ping_interval: Duration::from_millis(200),
            ..Limits::default()
        },
    );
    let mut ws = server.page();
    match ws.frame() {
        Some(Frame::Ping) => {}
        _ => panic!("expected a ping"),
    }
    ws.send_frame(0xA, b"");
    // Still served after answering.
    assert!(ws.claim());
}

// ------------------------------------------------------------- the lease

#[test]
fn requests_before_the_claim_are_refused_as_page_inactive() {
    let server = TestServer::start("inactive");
    let mut ws = server.page();
    let error = ws.error(1, "profiles", Value::Null);
    assert_eq!(error["code"], "PAGE_INACTIVE");
    assert_eq!(error["message"], "此分頁不是目前的控制分頁");
    assert!(error["recovery"].is_string());
    assert!(ws.claim());
    assert_eq!(ws.ok(2, "profiles", Value::Null), json!([]));
    // A second claim from the controller is answered ok.
    assert!(ws.claim());
}

#[test]
fn a_second_page_is_in_use_until_the_first_socket_closes() {
    let server = TestServer::start("lease");
    let first = server.controller();
    let mut second = server.page();
    assert!(!second.claim());
    let error = second.error(1, "profiles", Value::Null);
    assert_eq!(error["code"], "PAGE_INACTIVE");
    drop(first);
    // The page retries every 250 ms for 2 s; the lease is free well within that.
    let deadline = Instant::now() + Duration::from_secs(2);
    while !second.claim() {
        assert!(Instant::now() < deadline, "lease not freed");
        std::thread::sleep(Duration::from_millis(250));
    }
    assert_eq!(second.ok(2, "profiles", Value::Null), json!([]));
}

#[test]
fn the_dirty_mirror_is_cleared_when_the_controller_closes() {
    let server = TestServer::start("dirty");
    let service = server.handle.service();
    let mut ws = server.controller();
    ws.ok(
        1,
        "device-dirty",
        json!({"id":"device-files-1","dirty":true}),
    );
    assert!(service.needs_exit_confirmation());
    ws.ok(
        2,
        "device-dirty",
        json!({"id":"device-files-1","dirty":false}),
    );
    assert!(!service.needs_exit_confirmation());
    ws.ok(3, "custom-dirty", json!(true));
    ws.ok(
        4,
        "device-dirty",
        json!({"id":"device-editor-2","dirty":true}),
    );
    assert!(service.needs_exit_confirmation());
    // Another page cannot set it.
    let mut other = server.page();
    assert_eq!(
        other.error(1, "custom-dirty", json!(true))["code"],
        "PAGE_INACTIVE"
    );
    drop(ws);
    wait_until("the dirty mirror to clear", || {
        !service.needs_exit_confirmation()
    });
    assert!(other.claim());
}

#[test]
fn waiting_sockets_are_capped_without_locking_out_the_controller() {
    let server = TestServer::start("cap");
    let mut controller = server.controller();
    let waiting: Vec<_> = (0..4).map(|_| server.socket()).collect();
    let refused = Ws::open(server.port, &server.origin())
        .err()
        .expect("refused");
    assert_eq!(refused.status, 503);
    // The controller is unaffected.
    assert_eq!(controller.ok(1, "profiles", Value::Null), json!([]));
    drop(waiting);
    let mut next = None;
    wait_until("a free socket slot", || {
        next = Ws::open(server.port, &server.origin()).ok();
        next.is_some()
    });
    let mut next = next.unwrap();
    assert_eq!(next.auth(&server.token)["type"], "hello");
    assert!(!next.claim());
}

// --------------------------------------------------------------- prompts

fn prompt() -> Prompt {
    Prompt {
        title: "Verify SSH host identity".into(),
        message: "First connection\n\nfingerprint".into(),
        accept: "Trust and connect".into(),
        cancel: "Cancel".into(),
    }
}

#[test]
fn a_prompt_is_answered_by_the_page_that_got_it() {
    let server = TestServer::start("prompt");
    let mut ws = server.controller();
    let mut other = server.page();
    let host = server.handle.host();
    let asking = std::thread::spawn(move || host.confirm(prompt()));
    let message = ws.recv();
    let id = message["id"].as_u64().unwrap();
    assert_eq!(
        message,
        json!({"type":"prompt","id":id,"title":"Verify SSH host identity",
               "message":"First connection\n\nfingerprint","accept":"Trust and connect","cancel":"Cancel"})
    );
    // A reply from another socket does not count.
    other.send(&json!({"type":"prompt-reply","id":id,"approved":true}));
    assert_eq!(
        other.error(1, "profiles", Value::Null)["code"],
        "PAGE_INACTIVE"
    );
    ws.send(&json!({"type":"prompt-reply","id":id,"approved":true}));
    assert!(asking.join().unwrap());
    // And a refusal.
    let host = server.handle.host();
    let asking = std::thread::spawn(move || host.confirm(prompt()));
    let id = ws.recv()["id"].clone();
    ws.send(&json!({"type":"prompt-reply","id":id,"approved":false}));
    assert!(!asking.join().unwrap());
    // A request still runs while a prompt waits (it is not blocked behind it).
    let host = server.handle.host();
    let asking = std::thread::spawn(move || host.confirm(prompt()));
    let id = ws.recv()["id"].clone();
    assert_eq!(ws.ok(7, "profiles", Value::Null), json!([]));
    ws.send(&json!({"type":"prompt-reply","id":id,"approved":true}));
    assert!(asking.join().unwrap());
}

#[test]
fn a_prompt_is_false_when_its_page_disconnects_or_there_is_none() {
    let server = TestServer::start("prompt-gone");
    let host = server.handle.host();
    assert!(!host.confirm(prompt()), "no controller");
    let mut ws = server.controller();
    let host = server.handle.host();
    let asking = std::thread::spawn(move || host.confirm(prompt()));
    assert_eq!(ws.recv()["type"], "prompt");
    drop(ws);
    assert!(!asking.join().unwrap());
}

#[test]
fn a_timed_out_prompt_is_withdrawn() {
    let server = TestServer::with(
        "prompt-timeout",
        Limits {
            prompt_timeout: Duration::from_millis(300),
            ..Limits::default()
        },
    );
    assert_eq!(Limits::default().prompt_timeout, Duration::from_secs(300));
    let mut ws = server.controller();
    let host = server.handle.host();
    let asking = std::thread::spawn(move || host.confirm(prompt()));
    let id = ws.recv()["id"].clone();
    assert_eq!(ws.recv(), json!({"type":"prompt-cancel","id":id}));
    assert!(!asking.join().unwrap());
    // A late reply is ignored.
    ws.send(&json!({"type":"prompt-reply","id":id,"approved":true}));
    assert_eq!(ws.ok(1, "profiles", Value::Null), json!([]));
}

// ---------------------------------------------------------------- events

#[test]
fn events_go_to_the_controller_only() {
    let server = TestServer::start("events");
    let host = server.handle.host();
    assert!(!host.emit(Event::DevicesChanged), "no controller");
    let mut ws = server.controller();
    let mut other = server.page();
    assert!(host.emit(Event::Notice("n".into())));
    assert_eq!(
        ws.recv(),
        json!({"type":"event","topic":"notice","payload":"n"})
    );
    // The other page got nothing: its next message is the reply to its request.
    other.send(&json!({"type":"request","id":1,"command":"profiles","payload":null}));
    let reply = other.recv();
    assert_eq!(
        (&reply["type"], &reply["id"]),
        (&json!("response"), &json!(1))
    );
}

#[test]
fn terminal_output_past_the_watermark_is_dropped_with_one_marker() {
    let server = TestServer::with(
        "backpressure",
        Limits {
            terminal_watermark: 256 * 1024,
            ..Limits::default()
        },
    );
    assert_eq!(Limits::default().terminal_watermark, 4 * 1024 * 1024);
    let mut ws = server.controller();
    let host = server.handle.host();
    let chunk = "x".repeat(32 * 1024);
    let frames = 2048; // 64 MiB: far more than the socket buffers hold
    for i in 0..frames {
        if i == frames / 2 {
            assert!(host.emit(Event::Notice("middle".into())));
        }
        assert!(host.emit(Event::Terminal {
            id: "profile-a".into(),
            generation: 3,
            data: chunk.clone(),
        }));
    }
    assert!(host.emit(Event::Notice("end".into())));
    let mut received = 0usize;
    let mut notices = Vec::new();
    loop {
        let message = ws.recv();
        assert_eq!(message["type"], "event");
        match message["topic"].as_str().unwrap() {
            "notice" => notices.push(message["payload"].as_str().unwrap().to_owned()),
            "device-terminal" => {
                assert_eq!(message["payload"]["id"], "profile-a");
                assert_eq!(message["payload"]["generation"], 3);
                let data = message["payload"]["data"].as_str().unwrap();
                if data == "\r\n[output dropped]\r\n" {
                    break;
                }
                assert_eq!(data.len(), chunk.len());
                received += 1;
            }
            other => panic!("unexpected topic {other}"),
        }
    }
    assert!(received < frames, "nothing was dropped");
    assert!(received > 0);
    // Other events are never dropped, and the marker comes once the queue drained.
    assert_eq!(notices, ["middle", "end"]);
    // The controller is still connected and served.
    assert_eq!(ws.ok(1, "profiles", Value::Null), json!([]));
    assert!(host.emit(Event::Terminal {
        id: "profile-a".into(),
        generation: 3,
        data: "after".into(),
    }));
    assert_eq!(ws.recv()["payload"]["data"], "after");
}

#[test]
fn a_stalled_controller_is_closed_at_the_queue_cap_and_the_page_can_come_back() {
    let server = TestServer::with(
        "queue-cap",
        Limits {
            queue_cap: 1024 * 1024,
            ..Limits::default()
        },
    );
    assert_eq!(Limits::default().queue_cap, 64 * 1024 * 1024);
    let host = server.handle.host();
    let mut ws = server.controller();
    // A question is open on the socket when it stalls.
    let (answered, answer) = std::sync::mpsc::channel();
    let asking = server.handle.host();
    std::thread::spawn(move || {
        let _ = answered.send(asking.confirm(Prompt {
            title: "t".into(),
            message: "m".into(),
            accept: "y".into(),
            cancel: "n".into(),
        }));
    });
    assert_eq!(ws.recv()["type"], "prompt");
    // The tab stops reading while events keep coming (64 MiB: far more than
    // the socket buffers and the cap hold).
    let chunk = "x".repeat(64 * 1024);
    for _ in 0..1024 {
        if !host.emit(Event::Notice(chunk.clone())) {
            break;
        }
    }
    // The server gave up on the socket: no controller is left, the question
    // was answered "no", and the client's connection ends.
    wait_until("the stalled controller to be dropped", || {
        !host.emit(Event::Notice("probe".into()))
    });
    assert_eq!(
        answer.recv_timeout(Duration::from_secs(10)),
        Ok(false),
        "the open question stays unanswered"
    );
    // What was already in flight arrives, cut off where the server gave up;
    // then the connection ends (EOF or reset), without waiting for the peer.
    let mut sink = [0u8; 64 * 1024];
    loop {
        match ws.stream.read(&mut sink) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => break,
            Err(e) => panic!("the client's connection did not end: {e}"),
        }
    }
    // The page reconnects, takes the lease again and is served.
    let mut again = server.controller();
    assert_eq!(again.ok(1, "profiles", Value::Null), json!([]));
    assert!(host.emit(Event::Notice("fresh".into())));
    assert_eq!(again.recv()["payload"], "fresh");
}

// -------------------------------------------------------------- commands

#[test]
fn web_router_commands() {
    let server = TestServer::start("router");
    let service = server.handle.service();
    let mut ws = server.controller();
    assert_eq!(
        ws.ok(1, "language-set", json!({"language":"en"})),
        Value::Null
    );
    assert_eq!(service.tr("中", "en"), "en");
    assert_eq!(
        ws.error(2, "language-set", json!({"language":"fr"}))["code"],
        "INVALID_REQUEST"
    );
    for command in [
        "choose-key",
        "device-pick-files",
        "device-pick-folder",
        "webapps-open",
        "webapps-close",
        "webapps-home",
    ] {
        let error = ws.error(3, command, json!({"id":"x"}));
        assert_eq!(error["code"], "UNSUPPORTED_OPERATION", "{command}");
        assert_eq!(error["message"], "UNSUPPORTED_OPERATION: 不支援的操作");
    }
    // finish-exit without a pending exit is the desktop's error.
    assert_eq!(
        ws.error(4, "finish-exit", json!(true))["message"],
        "未要求結束程式"
    );
    ws.send(&json!({"type":"request","id":5,"command":"webapps-save",
                    "payload":{"name":"Docs","url":"https://example.com/"}}));
    // The event is emitted while the request runs, so it comes first.
    assert_eq!(ws.recv()["topic"], "webapps-changed");
    let saved = ws.recv();
    assert_eq!((&saved["id"], &saved["ok"]), (&json!(5), &json!(true)));
    let saved = saved["result"].clone();
    let list = ws.ok(6, "webapps-list", Value::Null);
    assert_eq!(
        list,
        json!([{"id":saved["id"],"name":"Docs","url":"https://example.com/","running":false}])
    );
    ws.ok(7, "webapps-remove", json!({"id":saved["id"]}));
    assert_eq!(ws.ok(8, "webapps-list", Value::Null), json!([]));
    // Unknown commands get the service's error.
    assert_eq!(
        ws.error(9, "no-such-command", Value::Null)["message"],
        "不支援的操作"
    );
}

#[test]
fn pc_list_lists_a_directory_and_reports_failures() {
    let server = TestServer::start("pc-list");
    let mut ws = server.controller();
    let root = server.dir.0.join("listing");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a.txt"), "a").unwrap();
    std::fs::write(root.join(".hidden"), "h").unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(root.join("sub"), root.join("link")).unwrap();
        std::os::unix::fs::symlink(root.join("gone"), root.join("broken")).unwrap();
    }
    let canonical = root.canonicalize().unwrap();
    // The page joins names with "/"; a trailing slash is the same directory.
    let listing = ws.ok(1, "pc-list", json!({"path":format!("{}/", root.display())}));
    assert_eq!(listing["path"], canonical.to_str().unwrap());
    assert_eq!(
        listing["parent"],
        canonical.parent().unwrap().to_str().unwrap()
    );
    let mut entries: Vec<_> = listing["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["name"].as_str().unwrap().to_owned(),
                e["dir"].as_bool().unwrap(),
            )
        })
        .collect();
    entries.sort();
    let mut expected = vec![
        (".hidden".to_owned(), false),
        ("a.txt".to_owned(), false),
        ("sub".to_owned(), true),
    ];
    if cfg!(unix) {
        expected.push(("broken".to_owned(), false));
        expected.push(("link".to_owned(), true));
    }
    expected.sort();
    assert_eq!(entries, expected);
    let top = ws.ok(2, "pc-list", json!({"path":"/"}));
    assert_eq!(top["path"], "/");
    assert_eq!(top["parent"], Value::Null);
    if let Some(home) = std::env::var_os("HOME").filter(|h| Path::new(h).is_dir()) {
        let listing = ws.ok(3, "pc-list", json!({"path":null}));
        assert_eq!(
            listing["path"],
            PathBuf::from(home)
                .canonicalize()
                .unwrap()
                .to_str()
                .unwrap()
        );
    }
    for path in [root.join("missing"), root.join("a.txt")] {
        let error = ws.error(4, "pc-list", json!({"path":path}));
        assert_eq!(error["code"], "OPERATION_FAILED");
        let message = error["message"].as_str().unwrap();
        assert!(message.starts_with("無法讀取資料夾："), "{message}");
        assert!(message.len() > "無法讀取資料夾：".len());
    }
    for path in [json!("relative/path"), json!(""), json!(42)] {
        let error = ws.error(5, "pc-list", json!({"path":path}));
        assert_eq!(error["message"], "INVALID_REQUEST: 需要有效的絕對路徑");
        assert_eq!(error["code"], "INVALID_REQUEST");
    }
}

#[test]
fn custom_apps_import_and_export_through_pc_paths() {
    let server = TestServer::start("custom");
    let mut ws = server.controller();
    let definition = json!({
        "version":1,"name":"Test app","icon":"terminal","targets":{"reader":"Reader","writer":"Writer"},
        "inputs":[{"id":"text","label":"文字","kind":"text","default":"","required":true}],
        "implementation":{"read":{"read":{"target":"reader","program":"printf","args":["%s","{{text}}"],"parser":"text"}},"write":{"write":{"target":"writer","program":"printf","args":["%s","{{text}}"],"parser":"text"}}},
        "views":[{"label":"Output","kind":"output","source":"read"}],"actions":[{"id":"save","label":"Save","operation":"write","refresh":["read"]}]
    });
    let saved = ws.ok(1, "custom-save", json!({"definition":definition}));
    let file = server.dir.0.join("custom-app.json");
    assert_eq!(
        ws.ok(2, "custom-export", json!({"id":saved["id"],"path":file})),
        true
    );
    let written: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    // Replacing an existing file is allowed (the page asked first).
    assert_eq!(
        ws.ok(3, "custom-export", json!({"id":saved["id"],"path":file})),
        true
    );
    let imported = ws.ok(4, "custom-import", json!({"path":file}));
    assert_eq!(imported, written);
    assert_eq!(imported["name"], "Test app");
    assert_eq!(
        ws.error(
            5,
            "custom-export",
            json!({"id":"00000000-0000-0000-0000-000000000000","path":file})
        )["message"],
        "找不到 App"
    );
    for payload in [
        json!({"id":saved["id"],"path":"custom-app.json"}),
        json!({"id":saved["id"]}),
    ] {
        assert_eq!(
            ws.error(6, "custom-export", payload)["message"],
            "INVALID_REQUEST: 需要有效的絕對路徑"
        );
    }
    assert_eq!(
        ws.error(7, "custom-import", json!({"path":"relative.json"}))["message"],
        "INVALID_REQUEST: 需要有效的絕對路徑"
    );
    // I/O errors as on the desktop.
    assert!(
        ws.error(
            8,
            "custom-import",
            json!({"path":server.dir.0.join("missing.json")})
        )["message"]
            .is_string()
    );
    // Oversized files are refused by the parser (it reads one byte past the limit).
    let big = server.dir.0.join("big.json");
    std::fs::write(&big, vec![b' '; 300 * 1024]).unwrap();
    assert_eq!(
        ws.error(9, "custom-import", json!({"path":big}))["code"],
        "OPERATION_FAILED"
    );
}

#[test]
fn an_imported_html_app_arrives_unbound_and_the_user_binds_it_afterwards() {
    let server = TestServer::start("htmlbind");
    let mut ws = server.controller();
    let definition = json!({"name":"T","html":"<p>x</p>","targets":{"far":"Far"}});
    // The import path (`app_install` from the page) installs the file's source
    // only: bindings in the file are the file author's choice of machine.
    let imported = ws.ok(
        1,
        "html-catalog",
        json!({"operation":"app_install","input":{"definition":definition,
            "bindings":{"far":{"type":"local"}}}}),
    );
    assert_eq!(imported["bindings"], json!({}));
    let id = imported["id"].as_str().unwrap().to_owned();
    let stored = ws.ok(
        2,
        "html-catalog",
        json!({"operation":"app_get","input":{"id":id}}),
    );
    assert_eq!(stored["bindings"], json!({}));
    // Binding is the user's own step (`app_update` from the source toolbar).
    let bound = ws.ok(
        3,
        "html-catalog",
        json!({"operation":"app_update","input":{"id":id,"revision":1,"definition":definition,
            "bindings":{"far":{"type":"local"}}}}),
    );
    assert_eq!(bound["bindings"]["far"]["type"], "local");
    assert_eq!(bound["revision"], 2);
}

#[test]
fn html_app_documents_are_single_use_with_the_document_headers() {
    let server = TestServer::start("htmlapp");
    let mut ws = server.controller();
    let app = ws.ok(
        1,
        "html-catalog",
        json!({"operation":"app_install","input":{"definition":{"name":"T","html":"<p id=\"x\">hello</p>","javascript":"1"}}}),
    );
    let id = app["id"].as_str().expect("app id").to_owned();
    let channel = "123e4567-e89b-12d3-a456-426614174000";
    let url_for = |ws: &mut Ws, n: u64| -> String {
        let url = ws.ok(n, "web-htmlapp-url", json!({"id":id,"channel":channel}));
        let url = url.as_str().unwrap().to_owned();
        assert!(url.starts_with("/htmlapp/"), "{url}");
        assert!(url.ends_with(&format!("?{channel}")), "{url}");
        url
    };
    let fetch = |path: &str, site: Option<&str>| {
        server.http(&format!(
            "GET {path} HTTP/1.1\r\nHost: {}\r\n{}Connection: close\r\n\r\n",
            server.host(),
            site.map(|s| format!("Sec-Fetch-Site: {s}\r\n"))
                .unwrap_or_default()
        ))
    };
    let url = url_for(&mut ws, 2);
    // A cross-site load is refused and does not use the address up.
    assert_eq!(fetch(&url, Some("cross-site")).status, 403);
    let document = fetch(&url, Some("same-origin"));
    assert_eq!(document.status, 200);
    assert!(document.text().contains("<p id=\"x\">hello</p>"));
    assert!(document.text().contains(channel));
    assert_eq!(
        document.header("content-type"),
        Some("text/html; charset=utf-8")
    );
    assert_eq!(
        document.header("content-security-policy"),
        Some(
            "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-src 'none'; sandbox allow-scripts; frame-ancestors 'self'"
        )
    );
    assert_eq!(document.header("cache-control"), Some("no-store"));
    assert_eq!(document.header("referrer-policy"), Some("no-referrer"));
    assert_eq!(document.header("x-content-type-options"), Some("nosniff"));
    document.assert_no_cors();
    // Single use.
    assert_eq!(fetch(&url, Some("same-origin")).status, 404);
    // Without Sec-Fetch-Site (older browsers) it works; with the wrong channel it does not.
    let url = url_for(&mut ws, 3);
    assert_eq!(fetch(&url, None).status, 200);
    let url = url_for(&mut ws, 4);
    let wrong = url.replace(channel, "00000000-0000-0000-0000-000000000000");
    assert_eq!(fetch(&wrong, None).status, 404);
    assert_eq!(fetch("/htmlapp/not-a-capability", None).status, 404);
    // Errors come back on the request.
    assert_eq!(
        ws.error(
            5,
            "web-htmlapp-url",
            json!({"id":"missing","channel":channel})
        )["message"],
        "INVALID_REQUEST: HTML App not found"
    );
    assert!(
        ws.error(6, "web-htmlapp-url", json!({"id":id,"channel":"bad"}))["message"].is_string()
    );
}

// -------------------------------------------------------------- shutdown

#[test]
fn exit_flushes_the_page_then_sends_shutdown_and_releases_the_lock() {
    let mut server = TestServer::start("exit");
    let mut ws = server.controller();
    server.handle.request_exit();
    assert_eq!(
        ws.recv(),
        json!({"type":"event","topic":"flush-settings","payload":null})
    );
    // The page saves, then answers.
    ws.ok(1, "custom-dirty", json!(false));
    ws.send(&json!({"type":"request","id":2,"command":"finish-exit","payload":true}));
    assert_eq!(
        ws.recv(),
        json!({"type":"response","id":2,"ok":true,"result":null})
    );
    assert_eq!(ws.recv(), json!({"type":"shutdown"}));
    assert_eq!(ws.closed(), Some(1000));
    assert_eq!(server.wait_exit(), 0);
    assert!(server.handle.service().closing());
    FrontEndLock::acquire(&server.data_dir, FrontEnd::Desktop).expect("lock released");
}

#[test]
fn exit_proceeds_when_the_page_does_not_answer_or_did_not_save() {
    let limits = Limits {
        flush_timeout: Duration::from_millis(300),
        ..Limits::default()
    };
    assert_eq!(Limits::default().flush_timeout, Duration::from_secs(2));
    // No answer within the limit.
    let mut server = TestServer::with("exit-timeout", limits.clone());
    let mut ws = server.controller();
    let mut waiting = server.page();
    let started = Instant::now();
    server.handle.request_exit();
    assert_eq!(ws.recv()["topic"], "flush-settings");
    assert_eq!(ws.recv(), json!({"type":"shutdown"}));
    assert!(started.elapsed() >= Duration::from_millis(250));
    assert_eq!(ws.closed(), Some(1000));
    // Authenticated pages without the lease are told too.
    assert_eq!(waiting.recv(), json!({"type":"shutdown"}));
    assert_eq!(waiting.closed(), Some(1000));
    assert_eq!(server.wait_exit(), 0);
    assert!(server.handle.service().closing());
    // finish-exit false: answered ok, and the server exits anyway.
    let mut server = TestServer::with("exit-unsaved", limits.clone());
    let mut ws = server.controller();
    server.handle.request_exit();
    assert_eq!(ws.recv()["topic"], "flush-settings");
    assert_eq!(ws.ok(1, "finish-exit", json!(false)), Value::Null);
    assert_eq!(ws.recv(), json!({"type":"shutdown"}));
    assert!(
        server.handle.service().closing(),
        "shutdown must stop accepting requests before closing the sockets"
    );
    assert_eq!(server.wait_exit(), 0);
    // A failed flush must still leave the service closing (no new connections).
    assert!(server.handle.service().closing());
    // No page: exits at once.
    let mut server = TestServer::with("exit-alone", limits);
    let mut unauthenticated = server.socket();
    let started = Instant::now();
    assert_eq!(server.exit(), 0);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(unauthenticated.closed(), Some(1001));
    FrontEndLock::acquire(&server.data_dir, FrontEnd::Desktop).expect("lock released");
}

#[test]
fn a_second_front_end_on_the_same_profile_is_refused() {
    let server = TestServer::start("locked");
    let runtime = shell_projection_web::runtime().unwrap();
    let error = runtime
        .block_on(Server::bind(ServerConfig {
            port: 0,
            data_dir: server.data_dir.clone(),
            app_dir_override: None,
            #[cfg(debug_assertions)]
            test_root: None,
            limits: Limits::default(),
        }))
        .err()
        .expect("refused");
    let message = error.to_string();
    assert!(
        message.contains("Another Shell Projection front end (the web server, PID"),
        "{message}"
    );
    assert!(
        message.contains("另一個 Shell Projection 前端"),
        "{message}"
    );
}

/// The real binary: start-up line, URL file, Host check, SIGINT → exit 0 and
/// the lock released. Isolated by HOME/XDG_DATA_HOME so the real profile is
/// never touched.
#[cfg(unix)]
#[test]
fn the_binary_prints_its_address_and_exits_cleanly_on_sigint() {
    use std::os::unix::fs::PermissionsExt;
    use std::process::{Command, Stdio};
    let dir = Directory::new("binary");
    let home = dir.0.join("home");
    std::fs::create_dir_all(&home).unwrap();
    let data_dir = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/dev.shell-projection.desktop")
    } else {
        dir.0.join("xdg/dev.shell-projection.desktop")
    };
    let url_file = dir.0.join("server-url.txt");
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_shell-projection-web"));
        command
            .args(["--port", "0", "--url-file"])
            .arg(&url_file)
            .env("HOME", &home)
            .env("XDG_DATA_HOME", dir.0.join("xdg"))
            .env("SHELL_PROJECTION_APP_DIR", dir.0.join("apps"))
            .env_remove("SHELL_PROJECTION_SMOKE")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    };
    let mut child = command().spawn().unwrap();
    wait_until("the URL file", || {
        std::fs::read_to_string(&url_file).is_ok_and(|s| s.ends_with('\n'))
    });
    let url = std::fs::read_to_string(&url_file)
        .unwrap()
        .trim()
        .to_owned();
    assert_eq!(
        std::fs::metadata(&url_file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let port: u16 = url
        .strip_prefix("http://127.0.0.1:")
        .and_then(|rest| rest.split_once('/'))
        .map(|(port, _)| port.parse().unwrap())
        .unwrap_or_else(|| panic!("{url}"));
    assert!(url.contains("/#token="));
    assert!(data_dir.join("front-end.lock").exists());
    let reply = http(
        port,
        &format!("GET / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"),
    );
    assert!(matches!(reply.status, 200 | 503));
    let reply = http(
        port,
        &format!("GET / HTTP/1.1\r\nHost: localhost:{port}\r\nConnection: close\r\n\r\n"),
    );
    assert_eq!(reply.status, 421);
    // A second server on the same profile names the first and exits 1;
    // the URL file is never overwritten.
    let second = command().output().unwrap();
    assert_eq!(second.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&second.stderr);
    assert!(
        stderr.contains("the web server, PID") || stderr.contains("cannot write"),
        "{stderr}"
    );
    assert!(second.stdout.is_empty());
    assert_eq!(std::fs::read_to_string(&url_file).unwrap().trim(), url);
    let status = Command::new("kill")
        .args(["-INT", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    let deadline = Instant::now() + Duration::from_secs(20);
    let exit = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(Instant::now() < deadline, "server did not exit");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(exit.code(), Some(0));
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    assert_eq!(stdout, format!("Shell Projection web server: {url}\n"));
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    assert_eq!(stderr, "", "nothing but the address is printed");
    FrontEndLock::acquire(&data_dir, FrontEnd::Desktop).expect("lock released");
}

/// A real local session on macOS (the only platform with one): connect,
/// list a directory, and see `devices-changed` on disconnect.
#[cfg(target_os = "macos")]
#[test]
fn a_local_session_works_through_the_socket() {
    let server = TestServer::start("local");
    let mut ws = server.controller();
    let entry = ws.ok(1, "device-connect", json!({"type":"local"}));
    let id = entry["profile"]["id"].clone();
    let generation = entry["generation"].clone();
    assert!(id.is_string(), "{entry}");
    let listing = ws.ok(
        2,
        "device-request",
        json!({"apiVersion":1,"session":{"id":id,"generation":generation},
               "operation":"files.list","input":server.dir.0}),
    );
    assert!(listing.to_string().contains("profile"), "{listing}");
    ws.send(
        &json!({"type":"request","id":3,"command":"device-disconnect",
                    "payload":{"id":id,"generation":generation}}),
    );
    let mut changed = false;
    loop {
        let message = ws.recv();
        if message["type"] == "event" && message["topic"] == "devices-changed" {
            changed = true;
        }
        if message["type"] == "response" && message["id"] == 3 {
            assert_eq!(message["ok"], true, "{message}");
            break;
        }
    }
    assert!(changed);
}

// ------------------------------------------------- UI test routes (debug)

#[cfg(debug_assertions)]
impl TestServer {
    fn smoke_post(&self, path: &str, origin: Option<&str>, body: &str) -> HttpReply {
        let origin = origin.map_or(String::new(), |o| format!("Origin: {o}\r\n"));
        self.http(&format!(
            "POST {path} HTTP/1.1\r\nHost: {}\r\n{origin}Content-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            self.host(),
            body.len()
        ))
    }
}

#[cfg(debug_assertions)]
#[test]
fn ui_test_routes_exist_only_in_a_test_run() {
    let server = TestServer::start("smoke-off");
    for path in ["/__smoke/prelude.js", "/__smoke/scenario.js"] {
        assert_eq!(server.get(path).status, 404, "{path}");
    }
    let origin = server.origin();
    for path in [
        "/__smoke/report",
        "/__smoke/progress",
        "/__smoke/drop-socket",
    ] {
        assert_ne!(
            server.smoke_post(path, Some(&origin), "{}").status / 100,
            2,
            "{path}"
        );
    }
    if shell_projection_web::ui_embedded() {
        assert!(!server.get("/").text().contains("/__smoke/"));
    }
}

#[cfg(debug_assertions)]
#[test]
fn ui_test_routes_need_the_host_and_for_posts_the_exact_origin() {
    let server = TestServer::smoke("smoke-admission");
    let root = server.root();
    if shell_projection_web::ui_embedded() {
        let index = server.get("/");
        assert_eq!(
            index
                .text()
                .matches(concat!(
                    r#"<script src="transport-web.js"></script>"#,
                    r#"<script src="/__smoke/prelude.js"></script>"#,
                    r#"<script src="bridge.js"></script>"#
                ))
                .count(),
            1
        );
        // The UI's own policy is unchanged.
        assert!(
            index
                .header("content-security-policy")
                .unwrap()
                .contains("script-src 'self'")
        );
    }
    let prelude = server.get("/__smoke/prelude.js");
    assert_eq!(prelude.status, 200);
    assert_eq!(
        prelude.header("content-type"),
        Some("text/javascript; charset=utf-8")
    );
    assert!(prelude.text().contains("__smokeReport"));
    assert_eq!(server.get("/__smoke/scenario.js").status, 200);
    let wrong_host = server.http(&format!(
        "GET /__smoke/prelude.js HTTP/1.1\r\nHost: localhost:{}\r\nConnection: close\r\n\r\n",
        server.port
    ));
    assert_eq!(wrong_host.status / 100, 4);
    let wrong_origin = format!("http://localhost:{}", server.port);
    for origin in [None, Some("null"), Some(wrong_origin.as_str())] {
        assert_eq!(
            server.smoke_post("/__smoke/progress", origin, "x").status,
            403,
            "{origin:?}"
        );
        assert_eq!(
            server
                .smoke_post("/__smoke/report", origin, r#"{"ok":true}"#)
                .status,
            403,
            "{origin:?}"
        );
    }
    assert!(!root.join("result.json").exists());
    let origin = server.origin();
    assert_eq!(
        server
            .smoke_post("/__smoke/progress", Some(&origin), "step one")
            .status,
        204
    );
    let log = std::fs::read_to_string(root.join("progress.log")).unwrap();
    assert!(log.contains("step one"), "{log}");
    assert_eq!(
        server
            .smoke_post("/__smoke/progress", Some(&origin), &"y".repeat(17 * 1024))
            .status,
        413
    );
    assert_eq!(
        server
            .smoke_post("/__smoke/report", Some(&origin), "not json")
            .status,
        400
    );
    assert!(!root.join("result.json").exists());
}

#[cfg(debug_assertions)]
#[test]
fn a_failed_report_writes_the_result_and_ends_the_server_with_1() {
    let mut server = TestServer::smoke("smoke-fail");
    let origin = server.origin();
    let reply = server.smoke_post(
        "/__smoke/report",
        Some(&origin),
        r#"{"ok":false,"error":"boom"}"#,
    );
    assert_eq!(reply.status, 204);
    assert_eq!(server.wait_exit(), 1);
    let result: Value =
        serde_json::from_slice(&std::fs::read(server.root().join("result.json")).unwrap()).unwrap();
    assert_eq!(result, json!({"ok":false,"error":"boom"}));
}

#[cfg(debug_assertions)]
#[test]
fn a_report_with_the_exit_flush_waits_for_the_page() {
    let body = r#"{"ok":true,"verify_exit_flush":true}"#;
    // The page finishes the flush: exit code 0.
    let mut server = TestServer::smoke("smoke-flush");
    let mut ws = server.controller();
    let origin = server.origin();
    assert_eq!(
        server
            .smoke_post("/__smoke/report", Some(&origin), body)
            .status,
        204
    );
    assert_eq!(ws.recv()["topic"], "flush-settings");
    assert_eq!(ws.ok(1, "finish-exit", json!(true)), Value::Null);
    assert_eq!(ws.recv(), json!({"type":"shutdown"}));
    assert_eq!(server.wait_exit(), 0);
    // No page finishes it: exit code 1.
    let mut server = TestServer::smoke("smoke-noflush");
    let origin = server.origin();
    assert_eq!(
        server
            .smoke_post("/__smoke/report", Some(&origin), body)
            .status,
        204
    );
    assert_eq!(server.wait_exit(), 1);
    assert!(server.root().join("result.json").exists());
}

#[cfg(debug_assertions)]
#[test]
fn drop_socket_cuts_the_controller_without_a_close_frame() {
    let server = TestServer::smoke("smoke-drop");
    let origin = server.origin();
    assert_eq!(
        server
            .smoke_post("/__smoke/drop-socket", Some(&origin), "")
            .status,
        409
    );
    let mut ws = server.controller();
    assert_eq!(
        server
            .smoke_post("/__smoke/drop-socket", Some(&origin), "")
            .status,
        204
    );
    assert_eq!(ws.closed(), None);
    // The lease is free again: a new page takes it.
    let _again = server.controller();
}
