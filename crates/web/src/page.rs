//! The connected pages: the single-controller lease, each socket's outbound
//! queue (with terminal backpressure), and the server's prompts. [`WebHost`] is
//! the service's view of all this.
//!
//! - At most [`MAX_WAITING_SOCKETS`] sockets that are not the controller
//!   (unauthenticated, or authenticated but without the lease) are open at a
//!   time; the controller is not counted, so they can never lock it out.
//! - `claim` succeeds if there is no controller or the socket already is it.
//!   The lease frees when the controller's socket closes; then the service's
//!   page state (dirty mirrors) is cleared under the same lock that the dirty
//!   commands take, so a late `device-dirty` of a closed socket cannot leak
//!   into the next page.
//! - Events go to the controller only. Past the watermark, `device-terminal`
//!   frames are dropped (never other frames) and one `[output dropped]` marker
//!   per affected terminal is queued once the queue has drained.
//! - A prompt belongs to the socket it was sent on: only that socket's reply
//!   counts, and it is answered with false when that socket closes, when it
//!   times out (then `prompt-cancel` is sent) or at shutdown.
use serde_json::{Value, json};
use shell_projection_service::{Event, Host, Prompt, Service};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex, MutexGuard, mpsc},
    time::Duration,
};
use tokio::sync::Notify;

use crate::ws;

/// Sockets without the lease that may be open at once.
pub const MAX_WAITING_SOCKETS: usize = 4;
/// The text of the marker that replaces dropped terminal output.
pub const DROPPED_MARKER: &str = "\r\n[output dropped]\r\n";

pub type ConnId = u64;

/// One JSON message in one text frame.
pub(crate) fn frame(message: &Value) -> Vec<u8> {
    ws::encode_text(&message.to_string())
}
fn event_frame(topic: &str, payload: Value) -> Vec<u8> {
    frame(&json!({"type":"event","topic":topic,"payload":payload}))
}

/// What the writer of a socket should do next.
pub(crate) enum Next {
    Frames(Vec<Vec<u8>>),
    /// Write this close frame and end the connection.
    Close(Vec<u8>),
    /// End without writing anything more.
    Stop,
    Wait,
}

#[derive(Default)]
struct Queue {
    frames: VecDeque<Vec<u8>>,
    /// Bytes queued and not yet written to the socket.
    bytes: usize,
    /// A close frame to send after everything queued before it.
    close: Option<Vec<u8>>,
    /// No more frames are accepted.
    closed: bool,
    /// Stop at once, dropping what is queued.
    stopped: bool,
    /// Terminal frames are being dropped until the queue drains.
    dropping: bool,
    /// Terminals that lost output, in the order they first did.
    dropped: Vec<(String, u64)>,
}

/// The outbound queue of one socket, filled from any thread and drained by
/// the socket's writer task.
pub struct Outbox {
    queue: Mutex<Queue>,
    notify: Notify,
    watermark: usize,
}
impl Outbox {
    pub(crate) fn new(watermark: usize) -> Self {
        Self {
            queue: Mutex::new(Queue::default()),
            notify: Notify::new(),
            watermark,
        }
    }
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }
    /// Queue a frame that is never dropped. False once the socket is closing.
    pub(crate) fn push(&self, frame: Vec<u8>) -> bool {
        let mut queue = self.lock();
        if queue.closed {
            return false;
        }
        queue.bytes += frame.len();
        queue.frames.push_back(frame);
        drop(queue);
        self.notify.notify_one();
        true
    }
    /// Queue terminal output, or drop it past the watermark.
    fn push_terminal(&self, id: &str, generation: u64, frame: Vec<u8>) {
        let mut queue = self.lock();
        if queue.closed {
            return;
        }
        if queue.dropping || queue.bytes + frame.len() > self.watermark {
            queue.dropping = true;
            if !queue
                .dropped
                .iter()
                .any(|(i, g)| i == id && *g == generation)
            {
                queue.dropped.push((id.to_owned(), generation));
            }
            return;
        }
        queue.bytes += frame.len();
        queue.frames.push_back(frame);
        drop(queue);
        self.notify.notify_one();
    }
    /// Send `frame` (a close frame) after everything already queued, then end.
    pub(crate) fn close(&self, frame: Vec<u8>) {
        let mut queue = self.lock();
        if queue.closed {
            return;
        }
        queue.closed = true;
        queue.close = Some(frame);
        drop(queue);
        self.notify.notify_one();
    }
    /// End at once (the peer is gone).
    pub(crate) fn stop(&self) {
        let mut queue = self.lock();
        queue.closed = true;
        queue.stopped = true;
        drop(queue);
        self.notify.notify_one();
    }
    pub(crate) fn next(&self) -> Next {
        let mut queue = self.lock();
        if queue.stopped {
            return Next::Stop;
        }
        if !queue.frames.is_empty() {
            return Next::Frames(queue.frames.drain(..).collect());
        }
        if queue.bytes == 0 && !queue.dropped.is_empty() {
            queue.dropping = false;
            let markers: Vec<_> = std::mem::take(&mut queue.dropped)
                .into_iter()
                .map(|(id, generation)| {
                    event_frame(
                        "device-terminal",
                        json!({"id":id,"generation":generation,"data":DROPPED_MARKER}),
                    )
                })
                .collect();
            queue.bytes += markers.iter().map(Vec::len).sum::<usize>();
            return Next::Frames(markers);
        }
        if let Some(close) = queue.close.take() {
            return Next::Close(close);
        }
        if queue.closed && queue.close.is_none() && queue.bytes == 0 {
            return Next::Stop;
        }
        Next::Wait
    }
    /// `n` bytes of taken frames reached the socket.
    pub(crate) fn written(&self, n: usize) {
        let mut queue = self.lock();
        queue.bytes = queue.bytes.saturating_sub(n);
    }
    pub(crate) async fn changed(&self) {
        self.notify.notified().await;
    }
}

pub struct Conn {
    pub id: ConnId,
    pub outbox: Arc<Outbox>,
}

struct PendingPrompt {
    conn: ConnId,
    reply: mpsc::SyncSender<bool>,
}

#[derive(Default)]
struct Inner {
    next_conn: ConnId,
    conns: HashMap<ConnId, (Arc<Conn>, bool)>,
    controller: Option<ConnId>,
    next_prompt: u64,
    prompts: HashMap<u64, PendingPrompt>,
    shutting_down: bool,
}

pub struct Page {
    inner: Mutex<Inner>,
    /// Signalled whenever a socket goes away.
    gone: Notify,
    prompt_timeout: Duration,
    watermark: usize,
}

impl Page {
    pub(crate) fn new(prompt_timeout: Duration, watermark: usize) -> Self {
        Self {
            inner: Mutex::new(Inner::default()),
            gone: Notify::new(),
            prompt_timeout,
            watermark,
        }
    }
    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Register a new socket, unless too many sockets are waiting or the
    /// server is shutting down.
    pub(crate) fn open(&self) -> Option<Arc<Conn>> {
        let mut inner = self.lock();
        let waiting = inner.conns.len() - usize::from(inner.controller.is_some());
        if inner.shutting_down || waiting >= MAX_WAITING_SOCKETS {
            return None;
        }
        inner.next_conn += 1;
        let conn = Arc::new(Conn {
            id: inner.next_conn,
            outbox: Arc::new(Outbox::new(self.watermark)),
        });
        inner.conns.insert(conn.id, (conn.clone(), false));
        Some(conn)
    }
    pub(crate) fn authenticated(&self, conn: ConnId) {
        if let Some(entry) = self.lock().conns.get_mut(&conn) {
            entry.1 = true;
        }
    }
    /// Take the lease if it is free or already ours.
    pub(crate) fn claim(&self, conn: ConnId) -> bool {
        let mut inner = self.lock();
        if inner.shutting_down || !inner.conns.contains_key(&conn) {
            return false;
        }
        match inner.controller {
            None => {
                inner.controller = Some(conn);
                true
            }
            Some(current) => current == conn,
        }
    }
    pub(crate) fn is_controller(&self, conn: ConnId) -> bool {
        self.lock().controller == Some(conn)
    }
    pub fn has_controller(&self) -> bool {
        self.lock().controller.is_some()
    }
    /// Run `f` only while `conn` holds the lease, with the lease held still.
    pub(crate) fn with_controller<R>(&self, conn: ConnId, f: impl FnOnce() -> R) -> Option<R> {
        let inner = self.lock();
        (inner.controller == Some(conn)).then(f)
    }
    /// The socket is gone: free its lease (clearing the page state) and answer
    /// its prompts with false. Idempotent.
    pub(crate) fn close(&self, conn: ConnId, service: &Service) {
        let mut inner = self.lock();
        if inner.conns.remove(&conn).is_none() {
            return;
        }
        if inner.controller == Some(conn) {
            inner.controller = None;
            service.clear_page_state();
        }
        // Dropping the senders answers the waiting `confirm` calls with false.
        inner.prompts.retain(|_, prompt| prompt.conn != conn);
        drop(inner);
        self.gone.notify_waiters();
    }
    pub(crate) fn prompt_reply(&self, conn: ConnId, id: u64, approved: bool) {
        let mut inner = self.lock();
        if inner.prompts.get(&id).is_some_and(|p| p.conn == conn)
            && let Some(prompt) = inner.prompts.remove(&id)
        {
            let _ = prompt.reply.try_send(approved);
        }
    }
    /// Stop taking sockets and prompts; withdraw open prompts. Returns every
    /// socket with whether it authenticated.
    pub(crate) fn begin_shutdown(&self) -> Vec<(Arc<Conn>, bool)> {
        let mut inner = self.lock();
        inner.shutting_down = true;
        for (id, prompt) in inner.prompts.drain().collect::<Vec<_>>() {
            if let Some((conn, _)) = inner.conns.get(&prompt.conn) {
                conn.outbox
                    .push(frame(&json!({"type":"prompt-cancel","id":id})));
            }
        }
        inner.conns.values().cloned().collect()
    }
    /// Wait until no socket is left.
    pub(crate) async fn all_gone(&self) {
        loop {
            let gone = self.gone.notified();
            if self.lock().conns.is_empty() {
                return;
            }
            gone.await;
        }
    }

    /// UI tests: end the controller's socket without a close frame, as a lost
    /// connection ends (the page sees 1006). False without a controller.
    #[cfg(debug_assertions)]
    pub(crate) fn drop_controller(&self) -> bool {
        match self.controller_outbox() {
            Some(outbox) => {
                outbox.stop();
                true
            }
            None => false,
        }
    }

    fn controller_outbox(&self) -> Option<Arc<Outbox>> {
        let inner = self.lock();
        let id = inner.controller?;
        inner.conns.get(&id).map(|(conn, _)| conn.outbox.clone())
    }

    fn emit(&self, event: Event) -> bool {
        let Some(outbox) = self.controller_outbox() else {
            return false;
        };
        match event {
            Event::Terminal {
                id,
                generation,
                data,
            } => {
                let frame = event_frame(
                    "device-terminal",
                    json!({"id":id,"generation":generation,"data":data}),
                );
                outbox.push_terminal(&id, generation, frame);
            }
            other => {
                let topic = other.topic();
                outbox.push(event_frame(topic, other.into_payload()));
            }
        }
        true
    }

    fn confirm(&self, prompt: Prompt) -> bool {
        let (reply, answer) = mpsc::sync_channel(1);
        let (id, outbox) = {
            let mut inner = self.lock();
            if inner.shutting_down {
                return false;
            }
            let Some(conn) = inner.controller else {
                return false;
            };
            let Some(outbox) = inner.conns.get(&conn).map(|(c, _)| c.outbox.clone()) else {
                return false;
            };
            inner.next_prompt += 1;
            let id = inner.next_prompt;
            inner.prompts.insert(id, PendingPrompt { conn, reply });
            (id, outbox)
        };
        outbox.push(frame(&json!({
            "type":"prompt","id":id,"title":prompt.title,"message":prompt.message,
            "accept":prompt.accept,"cancel":prompt.cancel,
        })));
        match answer.recv_timeout(self.prompt_timeout) {
            Ok(approved) => approved,
            Err(mpsc::RecvTimeoutError::Disconnected) => false,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if self.lock().prompts.remove(&id).is_some() {
                    outbox.push(frame(&json!({"type":"prompt-cancel","id":id})));
                    false
                } else {
                    // Answered (or withdrawn) just as the wait ended.
                    answer.try_recv().unwrap_or(false)
                }
            }
        }
    }
}

/// The service's front end: the controlling page.
pub struct WebHost(pub(crate) Arc<Page>);
impl Host for WebHost {
    fn emit(&self, event: Event) -> bool {
        self.0.emit(event)
    }
    fn confirm(&self, prompt: Prompt) -> bool {
        self.0.confirm(prompt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(frame: &[u8]) -> Value {
        // Server frames are unmasked; skip the header.
        let start = match frame[1] & 0x7f {
            126 => 4,
            127 => 10,
            _ => 2,
        };
        serde_json::from_slice(&frame[start..]).unwrap()
    }
    fn drain(outbox: &Outbox) -> Vec<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            match outbox.next() {
                Next::Frames(frames) => {
                    for frame in frames {
                        outbox.written(frame.len());
                        out.push(frame);
                    }
                }
                _ => return out,
            }
        }
    }

    #[test]
    fn terminal_output_past_the_watermark_becomes_one_marker_per_terminal() {
        let outbox = Outbox::new(100);
        let big = |data: &str| {
            event_frame(
                "device-terminal",
                json!({"id":"a","generation":1,"data":data}),
            )
        };
        outbox.push_terminal("a", 1, big("x"));
        outbox.push_terminal("a", 1, big(&"y".repeat(100)));
        outbox.push(event_frame("notice", json!("kept")));
        // Dropping continues until the queue drains, even for small frames.
        outbox.push_terminal("a", 1, big("z"));
        outbox.push_terminal("b", 2, big("w"));
        let frames: Vec<_> = drain(&outbox).iter().map(|f| text(f)).collect();
        assert_eq!(frames.len(), 4);
        assert_eq!(frames[0]["payload"]["data"], "x");
        assert_eq!(frames[1]["topic"], "notice");
        assert_eq!(
            frames[2]["payload"],
            json!({"id":"a","generation":1,"data":DROPPED_MARKER})
        );
        assert_eq!(frames[3]["payload"]["id"], "b");
        // After the markers, output flows again.
        outbox.push_terminal("a", 1, big("again"));
        let frames = drain(&outbox);
        assert_eq!(text(&frames[0])["payload"]["data"], "again");
    }

    #[test]
    fn close_comes_after_queued_frames_and_nothing_follows_it() {
        let outbox = Outbox::new(1 << 20);
        outbox.push(b"one".to_vec());
        outbox.close(b"close".to_vec());
        assert!(!outbox.push(b"late".to_vec()));
        let Next::Frames(frames) = outbox.next() else {
            panic!()
        };
        assert_eq!(frames, vec![b"one".to_vec()]);
        outbox.written(3);
        assert!(matches!(outbox.next(), Next::Close(f) if f == b"close"));
        assert!(matches!(outbox.next(), Next::Stop));
    }
}
