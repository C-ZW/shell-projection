//! Byte links underneath the serial protocol.
//!
//! The protocol only needs "read with timeout" and "write everything". Real
//! ports are opened with `serialport`; pseudo-terminals (QEMU `-serial pty`,
//! `socat`, test harnesses) are opened as raw file descriptors because the
//! `serialport` baud-rate ioctls fail on them with ENOTTY.
use std::{io, time::Duration};

/// A bidirectional byte stream used by [`super::SerialTransport`].
pub trait SerialLink: Send {
    /// Reads available bytes, waiting at most `timeout`. Returns `Ok(0)` when
    /// nothing arrived in time. An `Err` means the link itself failed.
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize>;
    /// Writes all bytes or fails. A failure is treated as a broken link.
    fn write_all(&mut self, data: &[u8]) -> io::Result<()>;
    /// Bytes written but not yet taken by the other end (`TIOCOUTQ`), or
    /// `None` when the link cannot tell. On a real UART this drains at the
    /// line rate; on a virtual console (QEMU pty) only while the guest reads.
    fn pending(&mut self) -> io::Result<Option<usize>> {
        Ok(None)
    }
    /// Discards bytes written but not yet taken by the other end.
    fn discard_output(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Stand-in after the transport closed its link: the real descriptor (and
/// with it the port locks) is dropped at once, even while other handles to
/// the transport are still alive.
pub(super) struct ClosedLink;

impl SerialLink for ClosedLink {
    fn read(&mut self, _: &mut [u8], _: Duration) -> io::Result<usize> {
        Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "serial link closed",
        ))
    }
    fn write_all(&mut self, _: &[u8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::NotConnected,
            "serial link closed",
        ))
    }
}

/// `serialport` backed link (used where raw descriptors are unavailable).
pub struct PortLink(pub Box<dyn serialport::SerialPort>);

impl SerialLink for PortLink {
    fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
        self.0
            .set_timeout(timeout.max(Duration::from_millis(1)))
            .map_err(io::Error::other)?;
        match io::Read::read(&mut self.0, buf) {
            Ok(n) => Ok(n),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(0)
            }
            Err(e) => Err(e),
        }
    }
    fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
        self.0
            .set_timeout(Duration::from_secs(10))
            .map_err(io::Error::other)?;
        io::Write::write_all(&mut self.0, data)?;
        io::Write::flush(&mut self.0)
    }
    fn pending(&mut self) -> io::Result<Option<usize>> {
        self.0
            .bytes_to_write()
            .map(|n| Some(n as usize))
            .map_err(io::Error::other)
    }
    fn discard_output(&mut self) -> io::Result<()> {
        self.0
            .clear(serialport::ClearBuffer::Output)
            .map_err(io::Error::other)
    }
}

#[cfg(unix)]
pub use fd::FdLink;

#[cfg(unix)]
mod fd {
    use super::*;
    use std::{
        ffi::CString,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        time::Instant,
    };

    /// Raw file-descriptor link (serial device, pty slave or pty master).
    pub struct FdLink {
        fd: OwnedFd,
        /// Cross-process lock file held for the lifetime of the link.
        _lock: Option<std::fs::File>,
    }

    impl FdLink {
        /// Wraps an already configured descriptor. It is switched to
        /// non-blocking mode; reads and writes are driven by `poll`.
        /// No lock is taken: the caller owns the descriptor's exclusivity.
        pub fn from_fd(fd: OwnedFd) -> io::Result<Self> {
            let raw = fd.as_raw_fd();
            // SAFETY: fcntl on a descriptor we own.
            unsafe {
                let flags = libc::fcntl(raw, libc::F_GETFL);
                if flags < 0 || libc::fcntl(raw, libc::F_SETFL, flags | libc::O_NONBLOCK) < 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(Self { fd, _lock: None })
        }

        pub(in super::super) fn set_lock(&mut self, lock: std::fs::File) {
            self._lock = Some(lock);
        }

        /// Opens a tty path without `serialport`: raw mode, best-effort baud.
        /// The descriptor is locked (`flock`) before its settings are touched.
        pub fn open_raw(path: &str, baud: u32) -> io::Result<Self> {
            let c = CString::new(path).map_err(|_| io::Error::other("path contains NUL"))?;
            // SAFETY: plain libc calls on a descriptor we own; termios is zeroed
            // and then filled by tcgetattr before use.
            unsafe {
                let raw = libc::open(
                    c.as_ptr(),
                    libc::O_RDWR | libc::O_NOCTTY | libc::O_NONBLOCK | libc::O_CLOEXEC,
                );
                if raw < 0 {
                    return Err(io::Error::last_os_error());
                }
                let fd = OwnedFd::from_raw_fd(raw);
                lock_fd(&fd)?;
                let mut t: libc::termios = std::mem::zeroed();
                if libc::tcgetattr(raw, &mut t) != 0 {
                    return Err(io::Error::last_os_error());
                }
                libc::cfmakeraw(&mut t);
                t.c_cflag |= libc::CLOCAL | libc::CREAD;
                t.c_cc[libc::VMIN] = 0;
                t.c_cc[libc::VTIME] = 0;
                if let Some(speed) = speed(baud) {
                    // Ignored by ptys; real ports normally go through serialport.
                    let _ = libc::cfsetispeed(&mut t, speed);
                    let _ = libc::cfsetospeed(&mut t, speed);
                }
                if libc::tcsetattr(raw, libc::TCSANOW, &t) != 0 {
                    return Err(io::Error::last_os_error());
                }
                Self::from_fd(fd)
            }
        }

        fn poll(&self, events: libc::c_short, timeout: Duration) -> io::Result<bool> {
            let mut p = libc::pollfd {
                fd: self.fd.as_raw_fd(),
                events,
                revents: 0,
            };
            let ms = timeout.as_millis().min(i32::MAX as u128) as libc::c_int;
            // SAFETY: one valid pollfd.
            let n = unsafe { libc::poll(&mut p, 1, ms) };
            if n < 0 {
                let e = io::Error::last_os_error();
                return if e.kind() == io::ErrorKind::Interrupted {
                    Ok(false)
                } else {
                    Err(e)
                };
            }
            if n == 0 {
                return Ok(false);
            }
            if p.revents & libc::POLLNVAL != 0 {
                return Err(io::Error::other("serial descriptor invalid"));
            }
            // POLLHUP/POLLERR fall through to read/write, which report the error
            // (or EOF) precisely.
            Ok(true)
        }
    }

    /// Takes `flock(LOCK_EX|LOCK_NB)` on a device descriptor. Works for real
    /// ttys and for pty slaves on macOS and Linux (TIOCEXCL does not stop a
    /// second open of a pty by the same user on macOS). `WouldBlock` means
    /// another descriptor holds it; filesystems without flock support are
    /// tolerated (the lock file still serialises Shell Projection processes).
    pub(super) fn lock_fd(fd: &OwnedFd) -> io::Result<()> {
        // SAFETY: flock on a descriptor we own.
        if unsafe { libc::flock(fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EWOULDBLOCK) => Err(io::Error::new(io::ErrorKind::WouldBlock, e)),
            Some(libc::EINTR) => lock_fd(fd),
            _ => Ok(()),
        }
    }

    fn speed(baud: u32) -> Option<libc::speed_t> {
        Some(match baud {
            9600 => libc::B9600,
            19200 => libc::B19200,
            38400 => libc::B38400,
            57600 => libc::B57600,
            115200 => libc::B115200,
            230400 => libc::B230400,
            _ => return None,
        })
    }

    impl SerialLink for FdLink {
        fn read(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<usize> {
            if !self.poll(libc::POLLIN, timeout)? {
                return Ok(0);
            }
            // SAFETY: buf is valid for buf.len() bytes.
            let n = unsafe {
                libc::read(
                    self.fd.as_raw_fd(),
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                )
            };
            if n > 0 {
                return Ok(n as usize);
            }
            if n == 0 {
                // EOF on a tty/pty means the other side hung up.
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "serial link closed",
                ));
            }
            let e = io::Error::last_os_error();
            match e.kind() {
                io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted => Ok(0),
                _ => Err(e),
            }
        }
        fn write_all(&mut self, mut data: &[u8]) -> io::Result<()> {
            let deadline = Instant::now() + Duration::from_secs(15);
            while !data.is_empty() {
                // SAFETY: data is valid for data.len() bytes.
                let n = unsafe {
                    libc::write(
                        self.fd.as_raw_fd(),
                        data.as_ptr() as *const libc::c_void,
                        data.len(),
                    )
                };
                if n > 0 {
                    data = &data[n as usize..];
                    continue;
                }
                let e = io::Error::last_os_error();
                if n == 0
                    || matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    )
                {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        return Err(io::Error::new(
                            io::ErrorKind::TimedOut,
                            "serial write blocked",
                        ));
                    }
                    self.poll(libc::POLLOUT, left.min(Duration::from_millis(200)))?;
                    continue;
                }
                return Err(e);
            }
            Ok(())
        }
        fn pending(&mut self) -> io::Result<Option<usize>> {
            let mut n: libc::c_int = 0;
            // SAFETY: TIOCOUTQ writes one int.
            if unsafe { libc::ioctl(self.fd.as_raw_fd(), libc::TIOCOUTQ, &mut n) } != 0 {
                // Not a tty (pipe, socket): unknown.
                return Ok(None);
            }
            Ok(Some(n.max(0) as usize))
        }
        fn discard_output(&mut self) -> io::Result<()> {
            // SAFETY: tcflush on a descriptor we own.
            if unsafe { libc::tcflush(self.fd.as_raw_fd(), libc::TCOFLUSH) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
    }
}

pub(super) const E_PORT_BUSY: &str = "Serial 連接埠正由另一個 Shell Projection 程序使用";

/// Cross-process port lock file: `<runtime dir>/shell-projection-<uid>/
/// serial-<device>-<crc>.lock`, keyed by the canonical device path (macOS
/// `/dev/cu.X` and `/dev/tty.X` share a key). The `flock` on it is released
/// when the descriptor closes, including on process death. The file itself is
/// left in place: deleting it would race with a concurrent opener.
#[cfg(unix)]
fn lock_file(path: &str) -> Result<std::fs::File, String> {
    use std::{
        io::{Read, Seek, Write},
        os::{
            fd::AsRawFd,
            unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        },
    };
    let canonical = std::fs::canonicalize(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string());
    let key = if cfg!(target_os = "macos") {
        canonical.replacen("/dev/cu.", "/dev/tty.", 1)
    } else {
        canonical
    };
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .unwrap_or_else(std::env::temp_dir);
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let dir = base.join(format!("shell-projection-{uid}"));
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    let meta = std::fs::symlink_metadata(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    if !meta.is_dir() || meta.uid() != uid || meta.mode() & 0o022 != 0 {
        return Err(format!("Serial 鎖定目錄不安全：{}", dir.display()));
    }
    let name: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    let file_path = dir.join(format!(
        "serial-{name}-{:08x}.lock",
        super::codec::posix_cksum(key.as_bytes())
    ));
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&file_path)
        .map_err(|e| format!("{}: {e}", file_path.display()))?;
    // SAFETY: flock on a descriptor we own.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        let mut owner = String::new();
        let _ = file.read_to_string(&mut owner);
        let owner = owner.trim();
        return Err(
            if !owner.is_empty() && owner.bytes().all(|b| b.is_ascii_digit()) {
                format!("{E_PORT_BUSY}（PID {owner}）")
            } else {
                E_PORT_BUSY.to_string()
            },
        );
    }
    let _ = file.set_len(0);
    let _ = file.rewind();
    let _ = write!(file, "{}", std::process::id());
    let _ = file.flush();
    Ok(file)
}

/// Opens a serial device exclusively. A lock file serialises Shell
/// Projection processes (and transports within one process) before the
/// device is touched; the device descriptor itself is then `flock`ed, and
/// real ports additionally get TIOCEXCL from `serialport`. Real ports use
/// `serialport`; if that fails (for example ENOTTY on a macOS pty), the path
/// is opened as a raw tty. A second opener fails at once with `E_PORT_BUSY`.
pub fn open_device(path: &str, baud: u32) -> Result<Box<dyn SerialLink>, String> {
    #[cfg(unix)]
    {
        use std::os::fd::{FromRawFd, IntoRawFd, OwnedFd};
        let guard = lock_file(path)?;
        let busy = |e: io::Error| {
            if e.kind() == io::ErrorKind::WouldBlock {
                E_PORT_BUSY.to_string()
            } else {
                e.to_string()
            }
        };
        let mut link = match serialport::new(path, baud)
            .timeout(Duration::from_millis(50))
            .open_native()
        {
            Ok(port) => {
                // SAFETY: into_raw_fd transfers ownership of the descriptor.
                let fd = unsafe { OwnedFd::from_raw_fd(port.into_raw_fd()) };
                fd::lock_fd(&fd).map_err(busy)?;
                FdLink::from_fd(fd).map_err(|e| e.to_string())?
            }
            Err(primary) => FdLink::open_raw(path, baud).map_err(|e| {
                if e.kind() == io::ErrorKind::WouldBlock {
                    E_PORT_BUSY.to_string()
                } else {
                    primary.to_string()
                }
            })?,
        };
        link.set_lock(guard);
        Ok(Box::new(link))
    }
    #[cfg(not(unix))]
    {
        serialport::new(path, baud)
            .timeout(Duration::from_millis(50))
            .open()
            .map(|p| Box::new(PortLink(p)) as Box<dyn SerialLink>)
            .map_err(|e| e.to_string())
    }
}
