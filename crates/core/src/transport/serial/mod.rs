//! Serial console transport: terminal passthrough for login, then a verified,
//! staged command protocol once GUI mode is enabled. See `proto.rs`.
//!
//! Failure classes (see `proto::Fail`): a *soft* failure fails one operation
//! and keeps GUI mode (the shell answered a resync afterwards); a *console*
//! failure means the session shell is gone (logout, reboot, replaced), so GUI
//! mode is left with a notice and the console stream resumes; a *fatal* or
//! *link* failure disconnects.
mod codec;
mod link;
mod proto;

use super::*;
pub use codec::{DigestTool, posix_cksum};
#[cfg(unix)]
pub use link::FdLink;
pub use link::{PortLink, SerialLink, open_device};
use proto::{Fail, Proto};
use std::{
    sync::{
        Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Instant,
};

pub const BAUD_RATES: [u32; 8] = [9600, 19200, 38400, 57600, 115200, 230400, 460800, 921600];

/// Link parameters. `baud` scales every protocol timeout; `latency` is the
/// allowance for target-side processing per exchange.
#[derive(Clone, Copy, Debug)]
pub struct SerialConfig {
    pub baud: u32,
    pub latency: Duration,
}
impl SerialConfig {
    pub fn new(baud: u32) -> Self {
        Self {
            baud,
            latency: Duration::from_secs(2),
        }
    }
}

pub struct SerialTransport {
    proto: Arc<Mutex<Proto>>,
    live: Arc<AtomicBool>,
    gui: Arc<AtomicBool>,
    /// Set by `disconnect`: the console reader stops taking the lock.
    closing: Arc<AtomicBool>,
    events: EventSink,
}

const E_GUI_ACTIVE: &str = "Serial GUI 模式使用中，主控台暫停；請先回到主控台";

impl SerialTransport {
    /// Opens `path` exclusively (see [`open_device`]): a second opener, in
    /// this or another process, fails at once.
    pub fn connect(path: &str, baud: u32, events: EventSink) -> Result<Self> {
        if !BAUD_RATES.contains(&baud) {
            return Err("Serial 鮑率無效".into());
        }
        let link = open_device(path, baud)?;
        Self::with_link(link, SerialConfig::new(baud), events)
    }

    /// Builds the transport over an arbitrary byte link (tests, custom links).
    pub fn with_link(
        link: Box<dyn SerialLink>,
        config: SerialConfig,
        events: EventSink,
    ) -> Result<Self> {
        if config.baud == 0 {
            return Err("Serial 鮑率無效".into());
        }
        let live = Arc::new(AtomicBool::new(true));
        let this = Self {
            proto: Arc::new(Mutex::new(Proto::new(
                link,
                config.baud,
                config.latency,
                live.clone(),
            ))),
            live,
            gui: Arc::new(AtomicBool::new(false)),
            closing: Arc::new(AtomicBool::new(false)),
            events,
        };
        let (proto, live, gui, closing, events) = (
            this.proto.clone(),
            this.live.clone(),
            this.gui.clone(),
            this.closing.clone(),
            this.events.clone(),
        );
        thread::spawn(move || {
            // An incomplete UTF-8 sequence at the end of a read, completed
            // by the next one.
            let mut pending: Vec<u8> = Vec::new();
            while live.load(Ordering::SeqCst) {
                if !gui.load(Ordering::SeqCst)
                    && !closing.load(Ordering::SeqCst)
                    && let Ok(mut proto) = proto.try_lock()
                    && !gui.load(Ordering::SeqCst)
                {
                    match proto.read_raw(Duration::from_millis(50)) {
                        Ok(bytes) if !bytes.is_empty() => {
                            pending.extend_from_slice(&bytes);
                            let text = take_utf8(&mut pending);
                            if !text.is_empty() {
                                events(TransportEvent::Terminal(text));
                            }
                        }
                        Ok(_) => {}
                        Err(e) => {
                            if live.swap(false, Ordering::SeqCst) {
                                proto.close();
                                events(TransportEvent::Notice(e.to_string()));
                                events(TransportEvent::Disconnected);
                            }
                        }
                    }
                }
                thread::sleep(Duration::from_millis(5));
            }
        });
        Ok(this)
    }

    /// Number of recovered frame errors (retransmissions and resyncs) so far.
    pub fn recovered_errors(&self) -> u64 {
        self.proto.lock().map(|p| p.retries).unwrap_or(0)
    }

    /// True while GUI mode owns the console (between a successful
    /// `gui_mode(true)` and `gui_mode(false)` or a console fallback).
    pub fn gui_active(&self) -> bool {
        self.connected() && self.gui.load(Ordering::SeqCst)
    }

    fn ensure_connected(&self) -> Result<()> {
        if self.connected() {
            Ok(())
        } else {
            Err("Serial 已中斷".into())
        }
    }

    fn lock(&self) -> Result<MutexGuard<'_, Proto>> {
        self.proto.lock().map_err(|_| "Serial 鎖錯誤".into())
    }

    fn mark_dead(&self) {
        if self.live.swap(false, Ordering::SeqCst) {
            if let Ok(mut proto) = self.proto.try_lock() {
                proto.close();
            }
            (self.events)(TransportEvent::Disconnected);
        }
    }

    /// Maps a protocol failure to the caller's error and the session state.
    /// Call without holding the proto lock.
    fn fail(&self, fail: Fail) -> String {
        match fail {
            Fail::Soft(message) => message,
            Fail::Console(message) => {
                self.gui.store(false, Ordering::SeqCst);
                (self.events)(TransportEvent::Notice(message.clone()));
                message
            }
            Fail::Fatal(message) => {
                self.mark_dead();
                message
            }
            Fail::Link(message) => {
                self.mark_dead();
                format!("{}：{message}", proto::E_UNKNOWN)
            }
        }
    }
}

impl Transport for SerialTransport {
    fn supports_terminal(&self) -> bool {
        true
    }
    fn supports_gui_mode(&self) -> bool {
        true
    }
    fn connected(&self) -> bool {
        self.live.load(Ordering::SeqCst)
    }
    /// `true`: take the console over (idempotent). `false`: release it —
    /// restore the tty settings changed at takeover, remove the staging
    /// directory and resume the console event stream. Waits for an operation
    /// in flight to finish first. GUI mode can be entered again afterwards.
    fn gui_mode(&self, value: bool) -> Result<()> {
        self.ensure_connected()?;
        if value {
            // `gui` changes only under the lock, and only once the takeover
            // succeeded: console input that waits for the lock meanwhile
            // (`terminal_write`) is refused only if GUI mode then is active.
            // The console reader stays out while the lock is held.
            let mut proto = self.lock()?;
            if proto.is_ready() {
                self.gui.store(true, Ordering::SeqCst);
                return Ok(());
            }
            let result = proto.takeover();
            if result.is_ok() {
                self.gui.store(true, Ordering::SeqCst);
            }
            drop(proto);
            result.map_err(|e| self.fail(e))
        } else {
            let mut proto = self.lock()?;
            proto.restore();
            self.gui.store(false, Ordering::SeqCst);
            Ok(())
        }
    }
    fn exec(&self, command: &str, options: ExecOptions) -> Result<CommandOutput> {
        self.ensure_connected()?;
        let mut proto = self.lock()?;
        if !self.gui.load(Ordering::SeqCst) || !proto.is_ready() {
            return Err("請先登入並啟用 Serial GUI 模式".into());
        }
        let result = proto.exec(command, &options.input, options.timeout, options.max_bytes);
        drop(proto);
        result.map_err(|e| self.fail(e))
    }
    fn terminal_open(&self) -> Result<()> {
        self.ensure_connected()
    }
    fn terminal_write(&self, value: &str) -> Result<()> {
        self.ensure_connected()?;
        // Checked before waiting for the lock (a GUI operation may hold it
        // for long), and again with it held: a takeover may have finished
        // meanwhile.
        if self.gui.load(Ordering::SeqCst) {
            return Err(E_GUI_ACTIVE.into());
        }
        let mut proto = self.lock()?;
        if self.gui.load(Ordering::SeqCst) {
            return Err(E_GUI_ACTIVE.into());
        }
        let result = proto.write_raw(value.as_bytes());
        drop(proto);
        result.map_err(|e| {
            self.mark_dead();
            e.to_string()
        })
    }
    /// Restores the tty and removes staging if idle, then closes the device
    /// descriptor, which releases the port locks. An operation in flight
    /// notices the closed session within ~100 ms and stops. Of concurrent
    /// callers, one does this and reports the disconnection; the others wait
    /// until it has closed the session.
    fn disconnect(&self) {
        if !self.live.load(Ordering::SeqCst) {
            return;
        }
        // The console reader holds the lock for up to 50 ms at a time and
        // releases it only briefly: keep it out, so the port is released
        // before this returns.
        if self.closing.swap(true, Ordering::SeqCst) {
            while self.live.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(10));
            }
            return;
        }
        let deadline = Instant::now() + Duration::from_millis(200);
        let mut guard = loop {
            if let Ok(proto) = self.proto.try_lock() {
                break Some(proto);
            }
            if Instant::now() >= deadline {
                break None;
            }
            thread::sleep(Duration::from_millis(10));
        };
        if let Some(proto) = guard.as_mut()
            && proto.is_ready()
        {
            proto.restore();
        }
        // A failing operation may have marked the link dead meanwhile (and
        // reported it): report it once.
        let was_live = self.live.swap(false, Ordering::SeqCst);
        match guard {
            Some(mut proto) => proto.close(),
            None => {
                // Busy: the operation sees `live == false` and returns; close
                // as soon as the lock is free.
                let proto = self.proto.clone();
                thread::spawn(move || {
                    if let Ok(mut proto) = proto.lock() {
                        proto.close();
                    }
                });
            }
        }
        if was_live {
            (self.events)(TransportEvent::Disconnected);
        }
    }
}

/// Decodes the complete part of `buffer` as UTF-8 and leaves an incomplete
/// sequence at its end in `buffer` for the next read (as the SSH terminal
/// does). Invalid bytes become U+FFFD.
fn take_utf8(buffer: &mut Vec<u8>) -> String {
    let mut text = String::new();
    loop {
        match std::str::from_utf8(buffer) {
            Ok(valid) => {
                text.push_str(valid);
                buffer.clear();
                return text;
            }
            Err(error) => {
                let good = error.valid_up_to();
                text.push_str(&String::from_utf8_lossy(&buffer[..good]));
                match error.error_len() {
                    Some(bad) => {
                        text.push('\u{FFFD}');
                        buffer.drain(..good + bad);
                    }
                    None => {
                        buffer.drain(..good);
                        return text;
                    }
                }
            }
        }
    }
}

impl Drop for SerialTransport {
    fn drop(&mut self) {
        self.disconnect();
    }
}

#[cfg(test)]
mod tests {
    use super::take_utf8;

    #[test]
    fn split_characters_wait_for_their_rest() {
        let mut buffer = b"A\xe4\xb8".to_vec();
        assert_eq!(take_utf8(&mut buffer), "A");
        assert_eq!(buffer, b"\xe4\xb8");
        buffer.extend_from_slice(b"\xadB");
        assert_eq!(take_utf8(&mut buffer), "中B");
        assert!(buffer.is_empty());
        // Invalid bytes are replaced, the rest still decodes.
        let mut buffer = b"a\xffb\xe4\xb8".to_vec();
        assert_eq!(take_utf8(&mut buffer), "a\u{FFFD}b");
        assert_eq!(buffer, b"\xe4\xb8");
    }
}
