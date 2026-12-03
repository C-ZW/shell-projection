mod local;
mod serial;
mod ssh;
use crate::Result;
pub use local::LocalTransport;
#[cfg(unix)]
pub use serial::FdLink;
pub use serial::{
    BAUD_RATES, DigestTool, PortLink, SerialConfig, SerialLink, SerialTransport, open_device,
    posix_cksum,
};
pub use ssh::{SshConfig, SshTransport};
use std::{sync::Arc, time::Duration};
#[derive(Clone)]
pub enum TransportEvent {
    Terminal(String),
    Notice(String),
    Disconnected,
}
pub type EventSink = Arc<dyn Fn(TransportEvent) + Send + Sync>;
pub fn silent_events() -> EventSink {
    Arc::new(|_| {})
}
pub struct ExecOptions {
    pub input: Vec<u8>,
    pub timeout: Duration,
    pub max_bytes: usize,
}
impl Default for ExecOptions {
    fn default() -> Self {
        Self {
            input: vec![],
            timeout: Duration::from_secs(20),
            max_bytes: 4 * 1024 * 1024,
        }
    }
}
#[derive(Debug)]
pub struct CommandOutput {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub code: i32,
}
pub trait Transport: Send + Sync {
    fn exec(&self, command: &str, options: ExecOptions) -> Result<CommandOutput>;
    fn connected(&self) -> bool;
    fn disconnect(&self);
    fn supports_terminal(&self) -> bool {
        false
    }
    fn supports_gui_mode(&self) -> bool {
        false
    }
    fn terminal_open(&self) -> Result<()> {
        Err("本機 driver 請使用執行命令；互動 PTY 尚未提供".into())
    }
    fn terminal_write(&self, _: &str) -> Result<()> {
        Err("終端機未開啟".into())
    }
    fn terminal_resize(&self, _: u32, _: u32) -> Result<()> {
        Ok(())
    }
    fn gui_mode(&self, _: bool) -> Result<()> {
        Ok(())
    }
}
