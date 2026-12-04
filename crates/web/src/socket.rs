//! One WebSocket connection: authentication, `hello`, `claim`, requests and
//! prompt replies (see `.scratch/web/protocol.md` sections 2–4 and 7).
//!
//! The reader runs in the connection's task; the writer is a second task that
//! drains the socket's [`Outbox`]. Requests run on the blocking pool (bounded
//! by the runtime and by the service's admission cap), so a request waiting in
//! `Host::confirm` never stops this reader from delivering the reply.
use crate::{
    page::{Conn, Next, Outbox, frame},
    rpc,
    server::{Either, Shared, select2},
    ws::{self, CloseCode, Decoder},
};
use serde_json::{Value, json};
use shell_projection_core::api::ApiError;
use std::{sync::Arc, time::Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The protocol version in `hello`.
pub const PROTOCOL: u32 = 1;
/// Largest message accepted before authentication (the page's token is at most
/// 512 characters).
const MAX_AUTH_MESSAGE: usize = 4096;
/// Largest JavaScript safe integer: request and prompt ids stay below it.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
const MAX_COMMAND_LEN: usize = 128;
/// The protocol's close code for a malformed or unexpected message.
const PROTOCOL_VIOLATION: u16 = 4400;

pub(crate) fn hello() -> Value {
    let native = cfg!(target_os = "macos");
    json!({
        "type":"hello","protocol":PROTOCOL,"platform":std::env::consts::OS,
        "localTools":native,"externalEditor":native,"revealInFinder":native,
    })
}

/// Serve one upgraded connection until it closes. Always frees the socket's
/// place in the page (and its lease) before returning.
pub(crate) async fn serve<IO>(shared: Arc<Shared>, conn: Arc<Conn>, io: IO, opened: Instant)
where
    IO: AsyncRead + AsyncWrite + Send + 'static,
{
    let (read, write) = tokio::io::split(io);
    let mut writer = tokio::spawn(write_loop(write, conn.outbox.clone()));
    let grace = shared.limits.close_grace;
    let mut reader = std::pin::pin!(read_loop(&shared, &conn, read, opened));
    match select2(reader.as_mut(), &mut writer).await {
        Either::Left(()) => {
            shared.page.close(conn.id, &shared.service);
            if tokio::time::timeout(grace, &mut writer).await.is_err() {
                writer.abort();
            }
        }
        Either::Right(_) => {
            // The writer ended: the server sent its close (shutdown), or the
            // peer is gone. Free the lease now; give the peer a moment to
            // answer the close before the socket is dropped.
            shared.page.close(conn.id, &shared.service);
            let _ = tokio::time::timeout(grace, reader).await;
        }
    }
    conn.outbox.stop();
}

async fn write_loop<W: AsyncWrite>(write: W, outbox: Arc<Outbox>) {
    let mut write = std::pin::pin!(write);
    loop {
        match outbox.next() {
            Next::Frames(frames) => {
                // A peer that stopped reading blocks the writes: stay ready to
                // be ended (peer gone, queue cap) while one is in flight.
                let sent = async {
                    for frame in frames {
                        write.write_all(&frame).await.map_err(drop)?;
                        outbox.written(frame.len());
                    }
                    write.flush().await.map_err(drop)
                };
                match select2(sent, outbox.stopped()).await {
                    Either::Left(Ok(())) => {}
                    Either::Left(Err(())) => {
                        outbox.stop();
                        return;
                    }
                    // Ended at once: drop the socket with the write unfinished.
                    Either::Right(()) => return,
                }
            }
            Next::Close(frame) => {
                let _ = write.write_all(&frame).await;
                let _ = write.flush().await;
                let _ = write.shutdown().await;
                return;
            }
            Next::Stop => {
                let _ = write.shutdown().await;
                return;
            }
            Next::Wait => outbox.changed().await,
        }
    }
}

enum Phase {
    /// Waiting for `auth` until the deadline.
    Unauthenticated,
    Authenticated,
}

/// Why the reader stops.
enum Stop {
    /// Close with this frame.
    Close(Vec<u8>),
    /// The peer is gone; send nothing.
    Gone,
}

fn close(code: u16, reason: &str) -> Stop {
    Stop::Close(ws::encode_close(
        CloseCode::new(code).unwrap_or(CloseCode::PROTOCOL_ERROR),
        reason,
    ))
}

async fn read_loop<R: AsyncRead>(shared: &Arc<Shared>, conn: &Arc<Conn>, read: R, opened: Instant) {
    let mut read = std::pin::pin!(read);
    let limits = &shared.limits;
    let auth_deadline = tokio::time::Instant::from_std(opened + limits.auth_timeout);
    let mut decoder = Decoder::with_max_message(MAX_AUTH_MESSAGE);
    let mut phase = Phase::Unauthenticated;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut last_heard = Instant::now();
    let stop = 'read: loop {
        let n = match phase {
            Phase::Unauthenticated => {
                match tokio::time::timeout_at(auth_deadline, read.read(&mut buffer)).await {
                    Ok(result) => result,
                    Err(_) => break close(CloseCode::UNAUTHORIZED.get(), "authentication timeout"),
                }
            }
            Phase::Authenticated => {
                match tokio::time::timeout(limits.ping_interval, read.read(&mut buffer)).await {
                    Ok(result) => result,
                    Err(_) => {
                        // Silent for a whole interval: ping, and give up on a
                        // peer that has not answered for two more.
                        if last_heard.elapsed() > limits.ping_interval * 3 {
                            break Stop::Gone;
                        }
                        conn.outbox.push(ws::encode_ping(b""));
                        continue;
                    }
                }
            }
        };
        let n = match n {
            Ok(0) | Err(_) => break Stop::Gone,
            Ok(n) => n,
        };
        last_heard = Instant::now();
        let mut input = &buffer[..n];
        loop {
            let event = match decoder.decode(&mut input) {
                Ok(Some(event)) => event,
                Ok(None) => break,
                Err(error) => break 'read Stop::Close(error.close_frame()),
            };
            match event {
                ws::Event::Ping(payload) => {
                    conn.outbox.push(ws::encode_pong(&payload));
                }
                ws::Event::Pong(_) => {}
                ws::Event::Close(received) => {
                    break 'read Stop::Close(ws::encode_close_reply(received.as_ref()));
                }
                ws::Event::Text(text) => match phase {
                    Phase::Unauthenticated => {
                        if let Err(stop) = authenticate(shared, conn, &text).await {
                            break 'read stop;
                        }
                        phase = Phase::Authenticated;
                        // The auth message ended on a frame boundary, so the
                        // rest of the input starts a frame for the new decoder.
                        decoder = Decoder::new();
                    }
                    Phase::Authenticated => {
                        if let Err(stop) = message(shared, conn, &text) {
                            break 'read stop;
                        }
                    }
                },
            }
        }
    };
    match stop {
        Stop::Close(frame) => conn.outbox.close(frame),
        Stop::Gone => conn.outbox.stop(),
    }
}

async fn authenticate(shared: &Arc<Shared>, conn: &Arc<Conn>, text: &str) -> Result<(), Stop> {
    let message: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let token = match (&message["type"], &message["token"]) {
        (Value::String(kind), Value::String(token)) if kind == "auth" => token,
        _ => {
            return Err(close(
                CloseCode::UNAUTHORIZED.get(),
                "authentication required",
            ));
        }
    };
    if !shared.token.verify(token.as_bytes()) {
        let failures = shared
            .failures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .record(Instant::now());
        // Slow guessing down in this connection only; never under the lock.
        tokio::time::sleep(crate::auth::failure_delay(failures)).await;
        return Err(close(
            CloseCode::UNAUTHORIZED.get(),
            "authentication failed",
        ));
    }
    shared.page.authenticated(conn.id);
    conn.outbox.push(frame(&hello()));
    Ok(())
}

fn safe_id(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .filter(|id| (1..=MAX_SAFE_INTEGER).contains(id))
}

fn message(shared: &Arc<Shared>, conn: &Arc<Conn>, text: &str) -> Result<(), Stop> {
    let unexpected = || close(PROTOCOL_VIOLATION, "unexpected message");
    let mut message: Value = serde_json::from_str(text).map_err(|_| unexpected())?;
    match message["type"].as_str() {
        Some("claim") => {
            let reply = if shared.page.claim(conn.id) {
                json!({"type":"claim","ok":true})
            } else {
                json!({"type":"claim","ok":false,"reason":"in-use"})
            };
            conn.outbox.push(frame(&reply));
        }
        Some("request") => {
            let id = safe_id(&message["id"]).ok_or_else(unexpected)?;
            let command = match message["command"].as_str() {
                Some(command) if !command.is_empty() && command.len() <= MAX_COMMAND_LEN => {
                    command.to_owned()
                }
                _ => return Err(unexpected()),
            };
            let payload = message
                .as_object_mut()
                .and_then(|m| m.remove("payload"))
                .unwrap_or(Value::Null);
            request(shared, conn, id, command, payload);
        }
        Some("prompt-reply") => {
            let id = safe_id(&message["id"]).ok_or_else(unexpected)?;
            let approved = message["approved"].as_bool().ok_or_else(unexpected)?;
            shared.page.prompt_reply(conn.id, id, approved);
        }
        _ => return Err(unexpected()),
    }
    Ok(())
}

fn response(id: u64, result: Result<Value, ApiError>) -> Vec<u8> {
    frame(&match result {
        Ok(result) => json!({"type":"response","id":id,"ok":true,"result":result}),
        Err(error) => json!({"type":"response","id":id,"ok":false,"error":error}),
    })
}

/// The error for a request from a socket that does not hold the lease.
pub(crate) fn page_inactive() -> ApiError {
    ApiError {
        code: "PAGE_INACTIVE".into(),
        message: "此分頁不是目前的控制分頁".into(),
        recovery: "Use the tab that controls Shell Projection, or close it and reload this tab."
            .into(),
    }
}

fn request(shared: &Arc<Shared>, conn: &Arc<Conn>, id: u64, command: String, payload: Value) {
    if !shared.page.is_controller(conn.id) {
        conn.outbox.push(response(id, Err(page_inactive())));
        return;
    }
    let admission = match shared.service.admit() {
        Ok(admission) => admission,
        Err(error) => {
            conn.outbox.push(response(id, Err(error.into())));
            return;
        }
    };
    let shared = shared.clone();
    let conn = conn.clone();
    tokio::spawn(async move {
        // Test runs log each request's name (never its payload), as the desktop does.
        #[cfg(debug_assertions)]
        let (label, started) = {
            let label = match payload.get("operation").and_then(Value::as_str) {
                Some(inner) => format!("{command} {}", inner.chars().take(40).collect::<String>()),
                None => command.clone(),
            };
            shared.service.test_log(&format!("> {label}"));
            (label, Instant::now())
        };
        let worker = shared.clone();
        let conn_id = conn.id;
        let outcome = tokio::task::spawn_blocking(move || {
            let outcome = rpc::dispatch(&worker, conn_id, &command, payload);
            drop(admission);
            outcome
        })
        .await
        .unwrap_or_else(|e| rpc::Outcome::error(e.to_string()));
        #[cfg(debug_assertions)]
        shared.service.test_log(&format!(
            "< {label} {} {}ms",
            if outcome.result.is_ok() {
                "ok"
            } else {
                "error"
            },
            started.elapsed().as_millis()
        ));
        conn.outbox.push(response(id, outcome.result));
        // The finish-exit response is queued before the shutdown message.
        if outcome.finished_exit {
            shared.exit.finished();
        }
    });
}
