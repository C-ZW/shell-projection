//! Serial console transport: terminal passthrough for login, then a verified,
//! staged command protocol once GUI mode is enabled. See `proto.rs`.
mod link;
mod proto;

use super::*;
#[cfg(unix)]
pub use link::FdLink;
pub use link::{PortLink, SerialLink, open_device};
pub use proto::{DigestTool, posix_cksum};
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
    events: EventSink,
}

impl SerialTransport {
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
        let this = Self {
            proto: Arc::new(Mutex::new(Proto::new(link, config.baud, config.latency))),
            live: Arc::new(AtomicBool::new(true)),
            gui: Arc::new(AtomicBool::new(false)),
            events,
        };
        let (proto, live, gui, events) = (
            this.proto.clone(),
            this.live.clone(),
            this.gui.clone(),
            this.events.clone(),
        );
        thread::spawn(move || {
            while live.load(Ordering::SeqCst) {
                if !gui.load(Ordering::SeqCst)
                    && let Ok(mut proto) = proto.try_lock()
                    && !gui.load(Ordering::SeqCst)
                {
                    match proto.read_raw(Duration::from_millis(50)) {
                        Ok(bytes) if !bytes.is_empty() => events(TransportEvent::Terminal(
                            String::from_utf8_lossy(&bytes).into_owned(),
                        )),
                        Ok(_) => {}
                        Err(e) => {
                            if live.swap(false, Ordering::SeqCst) {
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

    fn lock(&self) -> Result<MutexGuard<'_, Proto>> {
        self.proto.lock().map_err(|_| "Serial 鎖錯誤".into())
    }

    fn mark_dead(&self) {
        if self.live.swap(false, Ordering::SeqCst) {
            (self.events)(TransportEvent::Disconnected);
        }
    }

    fn fail(&self, fail: Fail) -> String {
        match fail {
            Fail::Soft(message) => message,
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
    fn gui_mode(&self, value: bool) -> Result<()> {
        if !self.connected() {
            return Err("Serial 已中斷".into());
        }
        if value {
            self.gui.store(true, Ordering::SeqCst);
            let mut proto = self.lock()?;
            if proto.is_ready() {
                return Ok(());
            }
            let result = proto.takeover();
            drop(proto);
            result.map_err(|e| {
                self.gui.store(false, Ordering::SeqCst);
                self.fail(e)
            })
        } else {
            let mut proto = self.lock()?;
            proto.restore();
            self.gui.store(false, Ordering::SeqCst);
            Ok(())
        }
    }
    fn exec(&self, command: &str, options: ExecOptions) -> Result<CommandOutput> {
        if !self.connected() {
            return Err("Serial 已中斷".into());
        }
        let mut proto = self.lock()?;
        if !self.gui.load(Ordering::SeqCst) || !proto.is_ready() {
            return Err("請先登入並啟用 Serial GUI 模式".into());
        }
        let result = proto.exec(command, &options.input, options.timeout, options.max_bytes);
        drop(proto);
        result.map_err(|e| self.fail(e))
    }
    fn terminal_open(&self) -> Result<()> {
        if !self.connected() {
            return Err("Serial 已中斷".into());
        }
        Ok(())
    }
    fn terminal_write(&self, value: &str) -> Result<()> {
        if !self.connected() || self.gui.load(Ordering::SeqCst) {
            return Err("Serial GUI 模式與登入主控台互斥；請重新連線".into());
        }
        let result = self.lock()?.write_raw(value.as_bytes());
        result.map_err(|e| {
            self.mark_dead();
            e.to_string()
        })
    }
    fn disconnect(&self) {
        if !self.live.load(Ordering::SeqCst) {
            return;
        }
        // Best effort: restore the tty and remove staging files if idle.
        let deadline = Instant::now() + Duration::from_millis(200);
        loop {
            if let Ok(mut proto) = self.proto.try_lock() {
                if proto.is_ready() {
                    proto.restore();
                }
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        self.mark_dead();
    }
}

impl Drop for SerialTransport {
    fn drop(&mut self) {
        self.disconnect();
    }
}
