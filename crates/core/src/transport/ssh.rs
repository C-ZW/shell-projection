use super::*;
use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use sha2::{Digest, Sha256};
use ssh2::{BlockDirections, Channel, ErrorCode, Session};
use std::{
    io::{Read, Write},
    net::{Shutdown, TcpStream, ToSocketAddrs},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Instant,
};
use zeroize::Zeroizing;
pub struct SshConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub auth: String,
    pub password: Zeroizing<String>,
    pub key_path: String,
    pub passphrase: Zeroizing<String>,
}
fn would_block(e: &ssh2::Error) -> bool {
    e.code() == ErrorCode::Session(-37)
}
fn outbound_pending(session: &Session) -> bool {
    matches!(
        session.block_directions(),
        BlockDirections::Outbound | BlockDirections::Both
    )
}
// Connection failures are shared by exec and the PTY reader. Command deadlines
// and output limits retain healthy sessions unless they abandon an unfinished
// packet or negotiation, which requires closing its transport.
struct Connection {
    tcp: TcpStream,
    live: AtomicBool,
    events: EventSink,
}
impl Connection {
    // An outbound EAGAIN retains a packet referencing this exact operation's
    // buffer. Its owner must finish the same call before releasing io_gate.
    // Inbound-only waits have no pending send and can yield to other channels.
    fn poll_io<T>(
        &self,
        session: &Session,
        deadline: Instant,
        mut call: impl FnMut() -> std::io::Result<T>,
    ) -> std::io::Result<T> {
        loop {
            match call() {
                Err(error)
                    if error.kind() == std::io::ErrorKind::WouldBlock
                        && outbound_pending(session) =>
                {
                    if Instant::now() >= deadline || !self.live.load(Ordering::SeqCst) {
                        self.lost();
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::TimedOut,
                            "SSH pending packet timed out; connection closed, inspect remote state",
                        ));
                    }
                    thread::sleep(Duration::from_millis(3));
                }
                result => return result,
            }
        }
    }
    fn poll_ssh<T>(
        &self,
        session: &Session,
        deadline: Instant,
        mut call: impl FnMut() -> std::result::Result<T, ssh2::Error>,
    ) -> std::result::Result<T, ssh2::Error> {
        loop {
            match call() {
                Err(error) if would_block(&error) && outbound_pending(session) => {
                    if Instant::now() >= deadline || !self.live.load(Ordering::SeqCst) {
                        self.lost();
                        return Err(error);
                    }
                    thread::sleep(Duration::from_millis(3));
                }
                result => return result,
            }
        }
    }
    fn lost(&self) {
        if self.live.swap(false, Ordering::SeqCst) {
            let _ = self.tcp.shutdown(Shutdown::Both);
            (self.events)(TransportEvent::Disconnected);
        }
    }
    fn ssh_error(&self, error: ssh2::Error) -> String {
        // libssh2: SOCKET_NONE, SOCKET_SEND, SOCKET_DISCONNECT, PROTO,
        // SOCKET_RECV and BAD_SOCKET. A closed channel is not a lost session.
        if matches!(
            error.code(),
            ErrorCode::Session(-1 | -7 | -13 | -14 | -43 | -45)
        ) {
            self.lost();
        }
        error.to_string()
    }
    fn io_error(&self, session: &Session, error: std::io::Error) -> String {
        // ssh2's std::io adapter retains the message but discards the code.
        if let Some(ssh_error) = ssh2::Error::last_session_error(session) {
            self.ssh_error(ssh_error);
        }
        if matches!(
            error.kind(),
            std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::NotConnected
                | std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::UnexpectedEof
        ) {
            self.lost();
        }
        error.to_string()
    }
    fn retry<T>(
        &self,
        deadline: Instant,
        mut f: impl FnMut() -> std::result::Result<T, ssh2::Error>,
    ) -> Result<T> {
        loop {
            match f() {
                Ok(value) => return Ok(value),
                Err(error) if would_block(&error) && Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(4))
                }
                Err(error) if would_block(&error) => {
                    // A partially negotiated request cannot be handed to a
                    // different caller after its owning retry loop ends.
                    self.lost();
                    return Err(error.to_string());
                }
                Err(error) => return Err(self.ssh_error(error)),
            }
        }
    }
}
pub struct SshTransport {
    session: Session,
    // libssh2's nonblocking packet/negotiation state is session-wide. Protect
    // retry sequences and individual streaming polls, not entire commands.
    io_gate: Arc<Mutex<()>>,
    connection: Arc<Connection>,
    terminal: Arc<Mutex<Option<Channel>>>,
}
impl SshTransport {
    pub fn connect(
        config: SshConfig,
        verify: impl FnOnce(&str) -> Result<bool>,
        events: EventSink,
    ) -> Result<Self> {
        if config.host.is_empty()
            || config.host.len() > 253
            || config.username.is_empty()
            || config.port == 0
        {
            return Err("SSH 連線設定無效".into());
        }
        let addresses = (config.host.as_str(), config.port)
            .to_socket_addrs()
            .map_err(|e| e.to_string())?;
        let mut tcp = None;
        for address in addresses.take(4) {
            if let Ok(stream) = TcpStream::connect_timeout(&address, Duration::from_secs(10)) {
                tcp = Some(stream);
                break;
            }
        }
        let tcp = tcp.ok_or("無法連接 SSH 主機")?;
        let mut session = Session::new().map_err(|e| e.to_string())?;
        session.set_tcp_stream(tcp.try_clone().map_err(|e| e.to_string())?);
        session.set_timeout(20000);
        session.handshake().map_err(|e| e.to_string())?;
        let key = session.host_key().ok_or("主機未提供 SSH 金鑰")?.0;
        let fingerprint = format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(key)));
        if !verify(&fingerprint)? {
            return Err("SSH 主機指紋驗證未通過".into());
        }
        match config.auth.as_str() {
            "agent" => session.userauth_agent(&config.username),
            "key" => session.userauth_pubkey_file(
                &config.username,
                None,
                Path::new(&config.key_path),
                if config.passphrase.is_empty() {
                    None
                } else {
                    Some(config.passphrase.as_str())
                },
            ),
            "password" => session.userauth_password(&config.username, &config.password),
            _ => return Err("SSH 驗證方式無效".into()),
        }
        .map_err(|e| e.to_string())?;
        if !session.authenticated() {
            return Err("SSH 驗證失敗".into());
        }
        session.set_blocking(false);
        session.set_keepalive(true, 15);
        Ok(Self {
            session,
            io_gate: Arc::new(Mutex::new(())),
            connection: Arc::new(Connection {
                tcp,
                live: AtomicBool::new(true),
                events,
            }),
            terminal: Arc::new(Mutex::new(None)),
        })
    }
}
impl Transport for SshTransport {
    fn supports_terminal(&self) -> bool {
        true
    }

    fn connected(&self) -> bool {
        self.connection.live.load(Ordering::SeqCst)
    }
    fn exec(&self, command: &str, options: ExecOptions) -> Result<CommandOutput> {
        if !self.connected() {
            return Err("SSH 已中斷".into());
        }
        let deadline = Instant::now() + options.timeout;
        let mut channel = {
            let _opening = self.io_gate.lock().map_err(|_| "SSH channel lock failed")?;
            let mut channel = self
                .connection
                .retry(deadline, || self.session.channel_session())?;
            self.connection.retry(deadline, || channel.exec(command))?;
            channel
        };
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut offset = 0;
        let mut eof_sent = false;
        let mut buf = [0u8; 8192];
        let result = (|| {
            loop {
                let io = self.io_gate.lock().map_err(|_| "SSH I/O lock failed")?;
                if !self.connected() {
                    return Err("SSH 中斷，操作結果未知".into());
                }
                if Instant::now() >= deadline {
                    return Err("SSH 命令逾時，遠端可能仍在執行；操作結果未知".into());
                }
                if offset < options.input.len() {
                    match self.connection.poll_io(&self.session, deadline, || {
                        channel.write(&options.input[offset..])
                    }) {
                        Ok(n) => offset += n,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(e) => return Err(self.connection.io_error(&self.session, e)),
                    }
                } else if !eof_sent {
                    match self
                        .connection
                        .poll_ssh(&self.session, deadline, || channel.send_eof())
                    {
                        Ok(()) => eof_sent = true,
                        Err(e) if would_block(&e) => {}
                        Err(e) => return Err(self.connection.ssh_error(e)),
                    }
                }
                let mut read_something = false;
                for (stream_id, destination) in [(0, &mut stdout), (1, &mut stderr)] {
                    match self.connection.poll_io(&self.session, deadline, || {
                        channel.stream(stream_id).read(&mut buf)
                    }) {
                        Ok(n) => {
                            destination.extend_from_slice(&buf[..n]);
                            read_something |= n > 0;
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                        Err(e) => return Err(self.connection.io_error(&self.session, e)),
                    }
                }
                if stdout.len() + stderr.len() > options.max_bytes {
                    return Err("SSH 輸出超過大小限制，結果未知".into());
                }
                if channel.eof() && !read_something {
                    break;
                }
                drop(io);
                if !read_something {
                    thread::sleep(Duration::from_millis(3));
                }
            }
            let _io = self.io_gate.lock().map_err(|_| "SSH I/O lock failed")?;
            self.connection.retry(deadline, || channel.wait_close())?;
            let signal = channel
                .exit_signal()
                .map_err(|e| self.connection.ssh_error(e))?;
            if signal.exit_signal.is_some() {
                return Err("遠端被訊號中止，結果未知".into());
            }
            Ok(CommandOutput {
                stdout,
                stderr,
                code: channel
                    .exit_status()
                    .map_err(|e| self.connection.ssh_error(e))?,
            })
        })();
        let _io = self.io_gate.lock().map_err(|_| "SSH I/O lock failed")?;
        if result.is_err() {
            let _ = self.connection.poll_ssh(
                &self.session,
                Instant::now() + Duration::from_secs(2),
                || channel.close(),
            );
        }
        drop(channel);
        result
    }
    fn terminal_open(&self) -> Result<()> {
        if !self.connected() {
            return Err("SSH 已中斷".into());
        }
        let mut guard = self.terminal.lock().map_err(|_| "終端機鎖錯誤")?;
        if guard.is_some() {
            return Ok(());
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        let channel = {
            let _opening = self.io_gate.lock().map_err(|_| "SSH channel lock failed")?;
            let mut channel = self
                .connection
                .retry(deadline, || self.session.channel_session())?;
            self.connection.retry(deadline, || {
                channel.request_pty("xterm-256color", None, Some((100, 28, 0, 0)))
            })?;
            self.connection.retry(deadline, || channel.shell())?;
            channel
        };
        *guard = Some(channel);
        drop(guard);
        let terminal = self.terminal.clone();
        let connection = self.connection.clone();
        let session = self.session.clone();
        let io_gate = self.io_gate.clone();
        thread::spawn(move || {
            let mut decoder = Vec::new();
            while connection.live.load(Ordering::SeqCst) {
                let mut guard = match terminal.lock() {
                    Ok(v) => v,
                    Err(_) => break,
                };
                let Some(channel) = guard.as_mut() else {
                    break;
                };
                let io = match io_gate.lock() {
                    Ok(io) => io,
                    Err(_) => break,
                };
                let mut buf = [0u8; 8192];
                match connection.poll_io(&session, Instant::now() + Duration::from_secs(5), || {
                    channel.read(&mut buf)
                }) {
                    Ok(0) if channel.eof() => {
                        *guard = None;
                        (connection.events)(TransportEvent::Terminal(
                            "\r\n[Shell 已結束]\r\n".into(),
                        ));
                        break;
                    }
                    Ok(n) => {
                        decoder.extend_from_slice(&buf[..n]);
                        emit_utf8(&mut decoder, &connection.events);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    Err(e) => {
                        (connection.events)(TransportEvent::Notice(
                            connection.io_error(&session, e),
                        ));
                        *guard = None;
                        break;
                    }
                }
                drop(io);
                drop(guard);
                thread::sleep(Duration::from_millis(8));
            }
        });
        Ok(())
    }
    fn terminal_write(&self, value: &str) -> Result<()> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut offset = 0;
        while offset < value.len() {
            let mut guard = self.terminal.lock().map_err(|_| "終端機鎖錯誤")?;
            let channel = guard.as_mut().ok_or("Shell 尚未開啟")?;
            let io = self.io_gate.lock().map_err(|_| "SSH I/O lock failed")?;
            match self.connection.poll_io(&self.session, deadline, || {
                channel.write(&value.as_bytes()[offset..])
            }) {
                Ok(0) => return Err("Shell 寫入失敗".into()),
                Ok(n) => offset += n,
                Err(e)
                    if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {}
                Err(e) => return Err(self.connection.io_error(&self.session, e)),
            }
            drop(io);
            drop(guard);
            if offset < value.len() {
                thread::sleep(Duration::from_millis(3));
            }
        }
        Ok(())
    }
    fn terminal_resize(&self, cols: u32, rows: u32) -> Result<()> {
        let mut guard = self.terminal.lock().map_err(|_| "終端機鎖錯誤")?;
        if let Some(channel) = guard.as_mut() {
            let _io = self.io_gate.lock().map_err(|_| "SSH I/O lock failed")?;
            self.connection
                .retry(Instant::now() + Duration::from_secs(2), || {
                    channel.request_pty_size(cols, rows, None, None)
                })?;
        }
        Ok(())
    }
    fn disconnect(&self) {
        self.connection.lost();
    }
}
impl Drop for SshTransport {
    fn drop(&mut self) {
        self.connection.lost();
    }
}
// Retain a split UTF-8 sequence between PTY packets.
fn emit_utf8(buffer: &mut Vec<u8>, events: &EventSink) {
    loop {
        match std::str::from_utf8(buffer) {
            Ok(text) => {
                if !text.is_empty() {
                    events(TransportEvent::Terminal(text.into()));
                }
                buffer.clear();
                break;
            }
            Err(error) => {
                let good = error.valid_up_to();
                if good > 0 {
                    events(TransportEvent::Terminal(
                        String::from_utf8_lossy(&buffer[..good]).into_owned(),
                    ));
                    buffer.drain(..good);
                }
                if let Some(length) = error.error_len() {
                    buffer.drain(..length);
                    events(TransportEvent::Terminal("�".into()));
                } else {
                    break;
                }
            }
        }
    }
}
