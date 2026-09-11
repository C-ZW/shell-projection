use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use serialport::SerialPort;
use std::{
    io::{Read, Write},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Instant,
};
pub struct SerialTransport {
    port: Arc<Mutex<Box<dyn SerialPort>>>,
    live: Arc<AtomicBool>,
    gui: Arc<AtomicBool>,
    events: EventSink,
}
impl SerialTransport {
    pub fn connect(path: &str, baud: u32, events: EventSink) -> Result<Self> {
        if ![9600, 19200, 38400, 57600, 115200, 230400, 460800, 921600].contains(&baud) {
            return Err("Serial 鮑率無效".into());
        }
        let port = serialport::new(path, baud)
            .timeout(Duration::from_millis(50))
            .open()
            .map_err(|e| e.to_string())?;
        let this = Self {
            port: Arc::new(Mutex::new(port)),
            live: Arc::new(AtomicBool::new(true)),
            gui: Arc::new(AtomicBool::new(false)),
            events,
        };
        let (port, live, gui, events) = (
            this.port.clone(),
            this.live.clone(),
            this.gui.clone(),
            this.events.clone(),
        );
        thread::spawn(move || {
            while live.load(Ordering::SeqCst) {
                if !gui.load(Ordering::SeqCst)
                    && let Ok(mut port) = port.try_lock()
                    && !gui.load(Ordering::SeqCst)
                {
                    let mut buf = [0u8; 4096];
                    match port.read(&mut buf) {
                        Ok(n) if n > 0 => events(TransportEvent::Terminal(
                            String::from_utf8_lossy(&buf[..n]).into_owned(),
                        )),
                        Err(e)
                            if !matches!(
                                e.kind(),
                                std::io::ErrorKind::TimedOut
                                    | std::io::ErrorKind::WouldBlock
                                    | std::io::ErrorKind::Interrupted
                            ) =>
                        {
                            live.store(false, Ordering::SeqCst);
                            events(TransportEvent::Notice(e.to_string()));
                            events(TransportEvent::Disconnected);
                        }
                        _ => {}
                    }
                }
                thread::sleep(Duration::from_millis(5));
            }
        });
        Ok(this)
    }
}
pub fn decode_frame(buffer: &[u8], id: &str) -> Result<Option<CommandOutput>> {
    let start = format!("\x1e{id}:START\x1f").into_bytes();
    let end = format!("\x1e{id}:END\x1f").into_bytes();
    let Some(from) = buffer.windows(start.len()).position(|w| w == start) else {
        return Ok(None);
    };
    let body = &buffer[from + start.len()..];
    let Some(to) = body.windows(end.len()).position(|w| w == end) else {
        return Ok(None);
    };
    let encoded: Vec<u8> = body[..to]
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    let decoded = STANDARD
        .decode(encoded)
        .map_err(|_| "Serial 資料受到干擾，或 Target 缺少 base64")?;
    let marker = format!("\0{id}:").into_bytes();
    let at = decoded
        .windows(marker.len())
        .rposition(|w| w == marker)
        .ok_or("Serial 結束狀態遺失")?;
    let code: i32 = std::str::from_utf8(&decoded[at + marker.len()..])
        .map_err(|_| "Serial 狀態無效")?
        .parse()
        .map_err(|_| "Serial 狀態無效")?;
    if !(0..=255).contains(&code) {
        return Err("Serial 狀態無效".into());
    }
    Ok(Some(CommandOutput {
        stdout: decoded[..at].to_vec(),
        stderr: vec![],
        code,
    }))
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
        self.gui.store(value, Ordering::SeqCst);
        Ok(())
    }
    fn exec(&self, command: &str, options: ExecOptions) -> Result<CommandOutput> {
        if !self.connected() {
            return Err("Serial 已中斷".into());
        }
        if !self.gui.load(Ordering::SeqCst) {
            return Err("請先登入並啟用 Serial GUI 模式".into());
        }
        if !options.input.is_empty() {
            return Err("Serial 不支援 stdin 寫入檔案，請使用 SSH".into());
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let encoded = STANDARD.encode(command);
        let line = format!(
            "printf '\\036{id}:START\\037'; {{ printf '%s' '{encoded}' | base64 -d | sh; __sp_rc=$?; printf '\\000{id}:%s' \"$__sp_rc\"; }} 2>&1 | base64; printf '\\036{id}:END\\037'\r"
        );
        if line.len() > 3000 {
            return Err("Serial 命令超過安全行長限制，請使用 SSH".into());
        }
        let mut port = self.port.lock().map_err(|_| "Serial 鎖錯誤")?;
        port.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
        let deadline = Instant::now() + options.timeout;
        let mut output = Vec::new();
        let mut buf = [0u8; 4096];
        while self.connected() && Instant::now() < deadline {
            match port.read(&mut buf) {
                Ok(n) => output.extend_from_slice(&buf[..n]),
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                    ) => {}
                Err(e) => {
                    self.disconnect();
                    return Err(e.to_string());
                }
            }
            if output.len() > options.max_bytes * 3 / 2 + 10000 {
                self.disconnect();
                return Err("Serial 輸出超過限制，已中斷；結果未知".into());
            }
            match decode_frame(&output, &id) {
                Ok(Some(result)) => return Ok(result),
                Ok(None) => {}
                Err(e) => {
                    self.disconnect();
                    return Err(e);
                }
            }
        }
        self.disconnect();
        Err("Serial 逾時或中斷，結果未知；已關閉連線".into())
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
        self.port
            .lock()
            .map_err(|_| "Serial 鎖錯誤")?
            .write_all(value.as_bytes())
            .map_err(|e| e.to_string())
    }
    fn disconnect(&self) {
        if self.live.swap(false, Ordering::SeqCst) {
            (self.events)(TransportEvent::Disconnected);
        }
    }
}
impl Drop for SerialTransport {
    fn drop(&mut self) {
        self.disconnect();
    }
}
