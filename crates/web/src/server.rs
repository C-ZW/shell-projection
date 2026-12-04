//! The server: front-end lock, loopback listener, shared state, and the exit
//! sequence (flush handshake with a 2 s limit, `shutdown` message, sessions
//! closed as the desktop's exit does, exit 0). See `docs/web.md`.
use crate::{
    auth::{CapabilityStore, FailureLog, Loopback, Token},
    http,
    page::{Page, WebHost},
};
use shell_projection_service::{
    MAX_ACTIVE_REQUESTS, Service, ServiceConfig,
    lock::{FrontEnd, FrontEndLock, LockError},
};
use std::{
    ffi::OsString,
    future::Future,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    pin::pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering},
    },
    task::Poll,
    time::Duration,
};
use tokio::{net::TcpListener, sync::Notify};

/// Timing and size limits. The defaults are the protocol's; tests shorten some.
#[derive(Clone, Debug)]
pub struct Limits {
    /// The first WebSocket message (`auth`) must arrive within this.
    pub auth_timeout: Duration,
    /// Server ping after this much silence from the page.
    pub ping_interval: Duration,
    /// A prompt is withdrawn (answered false) after this.
    pub prompt_timeout: Duration,
    /// How long the exit waits for `finish-exit` after `flush-settings`.
    pub flush_timeout: Duration,
    /// Queued bytes per socket past which terminal output is dropped.
    pub terminal_watermark: usize,
    /// Queued bytes per socket past which the socket is closed (the page then
    /// reconnects and re-reads the state). Terminal output never reaches it:
    /// it is dropped at the watermark first.
    pub queue_cap: usize,
    /// How long a closing socket waits for the other side.
    pub close_grace: Duration,
    /// Request headers must arrive within this.
    pub header_timeout: Duration,
    /// HTTP connections served at once, checked at accept time before any
    /// authentication; one more is closed at once. An upgraded WebSocket
    /// leaves this budget and is bounded by `page::MAX_WAITING_SOCKETS`.
    pub max_connections: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            auth_timeout: Duration::from_secs(5),
            ping_interval: Duration::from_secs(20),
            prompt_timeout: Duration::from_secs(5 * 60),
            flush_timeout: Duration::from_secs(2),
            terminal_watermark: 4 * 1024 * 1024,
            queue_cap: 64 * 1024 * 1024,
            close_grace: Duration::from_secs(1),
            header_timeout: Duration::from_secs(5),
            max_connections: 128,
        }
    }
}

pub struct ServerConfig {
    /// 0 picks a free port (tests).
    pub port: u16,
    /// The desktop's data directory (or a test directory).
    pub data_dir: PathBuf,
    /// `SHELL_PROJECTION_APP_DIR`, passed to the service as the desktop does.
    pub app_dir_override: Option<OsString>,
    /// `SHELL_PROJECTION_SMOKE`, debug builds only.
    #[cfg(debug_assertions)]
    pub test_root: Option<PathBuf>,
    pub limits: Limits,
}

/// Why the server could not start.
#[derive(Debug)]
pub enum StartError {
    /// Another front end holds this data directory.
    Lock(LockError),
    Bind(std::io::Error),
    Random(getrandom::Error),
}
impl std::fmt::Display for StartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use shell_projection_service::locale::Language;
        match self {
            // The UI language is not known here: both, as the desktop shows it.
            Self::Lock(error) => write!(
                f,
                "{}\n\n{}",
                error.message(Language::TraditionalChinese),
                error.message(Language::English)
            ),
            Self::Bind(error) => write!(f, "Could not listen on 127.0.0.1: {error}"),
            Self::Random(error) => write!(f, "Could not create the access token: {error}"),
        }
    }
}
impl std::error::Error for StartError {}

/// What the exit sequence waits for.
#[derive(Default)]
pub(crate) struct Exit {
    requests: AtomicU32,
    requested: Notify,
    /// A flush is pending: `finish-exit` ends the server.
    pending: AtomicBool,
    finished: AtomicBool,
    finished_notify: Notify,
    /// `finish-exit` answered the flush with `true`.
    flushed: AtomicBool,
    /// The process exit code (0 unless a UI test report says otherwise).
    code: AtomicI32,
    /// End without asking the page to flush (a UI test report without
    /// `verify_exit_flush`, as the desktop's `smoke_report` exits).
    skip_flush: AtomicBool,
    /// A UI test report asked for the flush: exit 1 if it did not finish.
    require_flush: AtomicBool,
}
impl Exit {
    pub(crate) fn request(&self) {
        self.requests.fetch_add(1, Ordering::SeqCst);
        self.requested.notify_waiters();
    }
    pub(crate) fn pending(&self) -> bool {
        self.pending.load(Ordering::SeqCst)
    }
    /// `finish-exit` saved the page's settings (payload `true`).
    pub(crate) fn flushed(&self) {
        self.flushed.store(true, Ordering::SeqCst);
    }
    /// UI tests: run the exit handshake as SIGINT does, and fail the run if the
    /// page does not finish it.
    #[cfg(debug_assertions)]
    pub(crate) fn end_after_flush(&self) {
        self.require_flush.store(true, Ordering::SeqCst);
        self.request();
    }
    /// UI tests: exit with `code` without the flush handshake.
    #[cfg(debug_assertions)]
    pub(crate) fn end_now(&self, code: i32) {
        self.code.store(code, Ordering::SeqCst);
        self.skip_flush.store(true, Ordering::SeqCst);
        self.request();
    }
    /// The `finish-exit` response has been queued.
    pub(crate) fn finished(&self) {
        self.finished.store(true, Ordering::SeqCst);
        self.finished_notify.notify_waiters();
    }
    async fn wait_requests(&self, count: u32) {
        loop {
            let notified = self.requested.notified();
            if self.requests.load(Ordering::SeqCst) >= count {
                return;
            }
            notified.await;
        }
    }
    async fn wait_finished(&self) {
        loop {
            let notified = self.finished_notify.notified();
            if self.finished.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }
}

/// An issued HTML-app document, redeemed once by `GET /htmlapp/<cap>?<channel>`.
pub(crate) struct HtmlDocument {
    pub channel: String,
    pub html: String,
}

pub(crate) struct Shared {
    pub service: Arc<Service>,
    pub page: Arc<Page>,
    pub loopback: Loopback,
    pub token: Token,
    pub failures: Mutex<FailureLog>,
    pub html_documents: Mutex<CapabilityStore<HtmlDocument>>,
    pub exit: Exit,
    pub limits: Limits,
    /// The Content-Security-Policy of the UI documents.
    pub csp: String,
}

pub struct Server {
    shared: Arc<Shared>,
    listener: TcpListener,
    lock: FrontEndLock,
}

/// Lets the owner of a running server ask it to exit (what SIGINT, SIGTERM and
/// SIGHUP do), and lets tests reach the service and its host.
#[derive(Clone)]
pub struct Handle(Arc<Shared>);
impl Handle {
    /// Start the exit sequence; a second call ends the flush wait early.
    pub fn request_exit(&self) {
        self.0.exit.request();
    }
    #[doc(hidden)]
    pub fn service(&self) -> Arc<Service> {
        self.0.service.clone()
    }
    #[doc(hidden)]
    pub fn host(&self) -> WebHost {
        WebHost::for_controller(self.0.page.clone())
    }
}

impl Server {
    /// Take the profile's front-end lock, bind 127.0.0.1 and start the service.
    pub async fn bind(config: ServerConfig) -> Result<Server, StartError> {
        let lock =
            FrontEndLock::acquire(&config.data_dir, FrontEnd::Web).map_err(StartError::Lock)?;
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, config.port)))
            .await
            .map_err(StartError::Bind)?;
        let port = listener.local_addr().map_err(StartError::Bind)?.port();
        let token = Token::generate().map_err(StartError::Random)?;
        let limits = config.limits;
        let page = Arc::new(Page::new(
            limits.prompt_timeout,
            limits.terminal_watermark,
            limits.queue_cap,
        ));
        let service = Service::new(
            ServiceConfig {
                data_dir: config.data_dir,
                app_dir_override: config.app_dir_override,
                #[cfg(debug_assertions)]
                test_root: config.test_root,
            },
            Arc::new(WebHost::events_only(page.clone())),
        );
        let loopback = Loopback::new(port);
        let csp = format!(
            "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; frame-src 'self'; connect-src 'self' ws://{}; object-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
            loopback.host()
        );
        Ok(Server {
            shared: Arc::new(Shared {
                service,
                page,
                loopback,
                token,
                failures: Mutex::new(FailureLog::new()),
                html_documents: Mutex::new(CapabilityStore::new(64)),
                exit: Exit::default(),
                limits,
                csp,
            }),
            listener,
            lock,
        })
    }

    pub fn port(&self) -> u16 {
        self.listener.local_addr().map(|a| a.port()).unwrap_or(0)
    }
    /// The address to open, with the access token in the fragment. Holding it
    /// is equivalent to a shell on this PC: print it once, log it nowhere.
    pub fn url(&self) -> String {
        format!(
            "{}/#token={}",
            self.shared.loopback.origin(),
            self.shared.token.as_str()
        )
    }
    pub fn handle(&self) -> Handle {
        Handle(self.shared.clone())
    }

    /// Serve until an exit is requested and finished. Returns the exit code.
    pub async fn run(self) -> i32 {
        let Server {
            shared,
            listener,
            lock,
        } = self;
        let stop_accepting = Arc::new(Notify::new());
        let accept = tokio::spawn(accept_loop(
            shared.clone(),
            listener,
            stop_accepting.clone(),
        ));
        shared.exit.wait_requests(1).await;
        exit_sequence(&shared).await;
        stop_accepting.notify_one();
        let _ = accept.await;
        drop(lock);
        let exit = &shared.exit;
        if exit.require_flush.load(Ordering::SeqCst) && !exit.flushed.load(Ordering::SeqCst) {
            #[cfg(debug_assertions)]
            shared
                .service
                .test_log("exit: the page did not finish the settings flush");
            return 1;
        }
        exit.code.load(Ordering::SeqCst)
    }
}

async fn accept_loop(shared: Arc<Shared>, listener: TcpListener, stop: Arc<Notify>) {
    let open = Arc::new(AtomicUsize::new(0));
    loop {
        let accepted = match select2(listener.accept(), stop.notified()).await {
            Either::Left(accepted) => accepted,
            Either::Right(()) => return,
        };
        let Ok((stream, _)) = accepted else {
            // Out of descriptors and the like: do not spin.
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        // Before any request is read: a local process that opens sockets
        // without finishing a request cannot take every descriptor.
        let Some(slot) = ConnectionSlot::take(&open, shared.limits.max_connections) else {
            drop(stream);
            continue;
        };
        let _ = stream.set_nodelay(true);
        let shared = shared.clone();
        tokio::spawn(async move {
            http::serve_connection(shared, stream).await;
            drop(slot);
        });
    }
}

/// One unit of the connection budget, released when dropped.
struct ConnectionSlot(Arc<AtomicUsize>);
impl ConnectionSlot {
    fn take(open: &Arc<AtomicUsize>, max: usize) -> Option<Self> {
        open.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
            (n < max).then_some(n + 1)
        })
        .ok()
        .map(|_| Self(open.clone()))
    }
}
impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn exit_sequence(shared: &Arc<Shared>) {
    let service = &shared.service;
    shared.exit.pending.store(true, Ordering::SeqCst);
    // With a controlling page, let it save its settings first.
    if !shared.exit.skip_flush.load(Ordering::SeqCst) && service.begin_exit_flush() {
        let wait = select2(shared.exit.wait_finished(), shared.exit.wait_requests(2));
        let _ = tokio::time::timeout(shared.limits.flush_timeout, wait).await;
    }
    // Every path closes the service to new connections: a page that reported
    // a failed flush also ends here, without `finish_exit` having done it.
    service.mark_closing();
    let shutdown = crate::page::frame(&serde_json::json!({"type":"shutdown"}));
    for (conn, authenticated) in shared.page.begin_shutdown() {
        if authenticated {
            conn.outbox.push(shutdown.clone());
            conn.outbox
                .close(crate::ws::encode_close(crate::ws::CloseCode::NORMAL, ""));
        } else {
            conn.outbox.close(crate::ws::encode_close(
                crate::ws::CloseCode::GOING_AWAY,
                "",
            ));
        }
    }
    let _ = tokio::time::timeout(shared.limits.close_grace * 2, shared.page.all_gone()).await;
    // As the desktop's RunEvent::Exit: cancel jobs, close every session.
    let closing = service.clone();
    let _ = tokio::time::timeout(
        Duration::from_secs(10),
        tokio::task::spawn_blocking(move || closing.shutdown()),
    )
    .await;
}

/// The runtime the server runs on: a small reactor plus a blocking pool sized
/// for the service's admission cap (each admitted request holds one thread).
pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(MAX_ACTIVE_REQUESTS + 4)
        .thread_name("shell-projection-web")
        .enable_all()
        .build()
}

pub(crate) enum Either<A, B> {
    Left(A),
    Right(B),
}
/// The first of two futures to finish (no `tokio::select!`: the `macros`
/// feature would add a crate).
pub(crate) async fn select2<A: Future, B: Future>(a: A, b: B) -> Either<A::Output, B::Output> {
    let mut a = pin!(a);
    let mut b = pin!(b);
    std::future::poll_fn(|cx| {
        if let Poll::Ready(value) = a.as_mut().poll(cx) {
            return Poll::Ready(Either::Left(value));
        }
        if let Poll::Ready(value) = b.as_mut().poll(cx) {
            return Poll::Ready(Either::Right(value));
        }
        Poll::Pending
    })
    .await
}
