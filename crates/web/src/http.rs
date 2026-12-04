//! HTTP/1.1: the embedded UI, `GET /ws` and `GET /htmlapp/<cap>?<channel>`.
//!
//! Every request: a request target in absolute or authority form is refused
//! (400; its authority would override `Host`), `Host` must be exactly
//! `127.0.0.1:PORT` (421), and no CORS header is ever sent. Static files take
//! GET and HEAD; `/ws` and `/htmlapp/` take GET only (405 otherwise).
use crate::{
    assets,
    auth::{HeaderLookup, check_fetch_site},
    server::Shared,
    socket,
    ws::{self, HandshakeError},
};
use bytes::Bytes;
use http_body_util::Full;
use hyper::{
    Method, Request, Response, StatusCode, Version,
    body::Incoming,
    header::{self, HeaderValue},
};
use hyper_util::rt::{TokioIo, TokioTimer};
use std::{convert::Infallible, sync::Arc, time::Instant};
use tokio::net::TcpStream;

/// The Content-Security-Policy of an HTML-app document: the desktop's
/// `htmlapp:` policy plus `frame-ancestors 'self'`.
pub const HTMLAPP_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src data:; connect-src 'none'; form-action 'none'; base-uri 'none'; frame-src 'none'; sandbox allow-scripts; frame-ancestors 'self'";
pub const NOT_BUILT: &str = "The Shell Projection web UI is not built into this server.\nRun npm run build:frontend, then build shell-projection-web again.\n";

pub(crate) async fn serve_connection(shared: Arc<Shared>, stream: TcpStream) {
    let header_timeout = shared.limits.header_timeout;
    let service = hyper::service::service_fn(move |request: Request<Incoming>| {
        let shared = shared.clone();
        async move {
            #[cfg(debug_assertions)]
            if crate::smoke::wants(&shared, request.uri().path()) {
                if let Some(reply) = rejection(&shared, &request) {
                    return Ok(reply);
                }
                let mut reply = crate::smoke::handle(&shared, request).await;
                secure(&mut reply, &shared.csp, false);
                return Ok::<_, Infallible>(reply);
            }
            Ok::<_, Infallible>(handle(&shared, request))
        }
    });
    let _ = hyper::server::conn::http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(header_timeout)
        .max_buf_size(64 * 1024)
        .serve_connection(TokioIo::new(stream), service)
        .with_upgrades()
        .await;
}

type Reply = Response<Full<Bytes>>;

fn plain(status: StatusCode, text: &'static str) -> Reply {
    let mut response = Response::new(Full::new(Bytes::from_static(text.as_bytes())));
    *response.status_mut() = status;
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    response
}

/// Headers on every response except the WebSocket upgrade.
fn secure(response: &mut Reply, csp: &str, framed: bool) {
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(csp) {
        headers.insert(header::CONTENT_SECURITY_POLICY, value);
    }
    headers.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static(if framed { "SAMEORIGIN" } else { "DENY" }),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("same-origin"),
    );
}

/// The checks every request passes first: no absolute or authority form, and
/// the exact `Host`. The reply refusing a request that fails them.
fn rejection(shared: &Shared, request: &Request<Incoming>) -> Option<Reply> {
    let uri = request.uri();
    if uri.scheme().is_some() || uri.authority().is_some() {
        let mut reply = plain(StatusCode::BAD_REQUEST, "Bad request\n");
        secure(&mut reply, &shared.csp, false);
        return Some(reply);
    }
    if shared
        .loopback
        .check_host(&request.headers().all_values("host"))
        .is_err()
    {
        let mut reply = plain(StatusCode::MISDIRECTED_REQUEST, "Misdirected request\n");
        secure(&mut reply, &shared.csp, false);
        return Some(reply);
    }
    None
}

fn handle(shared: &Arc<Shared>, mut request: Request<Incoming>) -> Reply {
    if let Some(reply) = rejection(shared, &request) {
        return reply;
    }
    let path = request.uri().path().to_owned();
    if path == "/ws" {
        return upgrade(shared, &mut request);
    }
    if let Some(capability) = path.strip_prefix("/htmlapp/") {
        let mut reply = html_document(shared, &request, capability);
        secure(&mut reply, HTMLAPP_CSP, true);
        return reply;
    }
    let mut reply = static_file(shared, &request, &path);
    secure(&mut reply, &shared.csp, false);
    reply
}

fn static_file(shared: &Shared, request: &Request<Incoming>, path: &str) -> Reply {
    if request.method() != Method::GET && request.method() != Method::HEAD {
        return plain(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed\n");
    }
    if assets::ASSETS.is_empty() {
        return plain(StatusCode::SERVICE_UNAVAILABLE, NOT_BUILT);
    }
    let path = if path == "/" { "/index.html" } else { path };
    match assets::find(path) {
        Some((content_type, bytes)) => {
            // UI test runs load the test prelude from index.html.
            #[cfg(debug_assertions)]
            let body = match path {
                "/index.html" => crate::smoke::index(shared, bytes),
                _ => None,
            }
            .unwrap_or(Bytes::from_static(bytes));
            #[cfg(not(debug_assertions))]
            let body = {
                let _ = shared;
                Bytes::from_static(bytes)
            };
            let mut response = Response::new(Full::new(body));
            response
                .headers_mut()
                .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
            response
        }
        None => plain(StatusCode::NOT_FOUND, "Not found\n"),
    }
}

fn html_document(shared: &Shared, request: &Request<Incoming>, capability: &str) -> Reply {
    if request.method() != Method::GET {
        return plain(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed\n");
    }
    if check_fetch_site(&request.headers().all_values("sec-fetch-site")).is_err() {
        return plain(StatusCode::FORBIDDEN, "Forbidden\n");
    }
    let document = shared
        .html_documents
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .redeem(capability.as_bytes(), Instant::now());
    match document {
        Some(document) if request.uri().query() == Some(document.channel.as_str()) => {
            let mut response = Response::new(Full::new(Bytes::from(document.html)));
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            response
        }
        // As the desktop's `htmlapp:` handler answers an unknown document.
        _ => {
            let mut response = plain(StatusCode::NOT_FOUND, "HTML App unavailable");
            response.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("text/html; charset=utf-8"),
            );
            response
        }
    }
}

/// The 101 answer (bare, as `ws.rs` requires), or a refusal with the usual headers.
fn upgrade(shared: &Arc<Shared>, request: &mut Request<Incoming>) -> Reply {
    let refuse = |mut reply: Reply| {
        secure(&mut reply, &shared.csp, false);
        reply
    };
    if request.method() != Method::GET {
        return refuse(plain(
            StatusCode::METHOD_NOT_ALLOWED,
            "Method not allowed\n",
        ));
    }
    if request.version() != Version::HTTP_11 {
        return refuse(plain(StatusCode::BAD_REQUEST, "Bad request\n"));
    }
    if shared
        .loopback
        .check_origin(&request.headers().all_values("origin"))
        .is_err()
    {
        return refuse(plain(StatusCode::FORBIDDEN, "Forbidden\n"));
    }
    let accept = match ws::validate_upgrade(request.headers()).map(HeaderValue::try_from) {
        Ok(Ok(accept)) => accept,
        Ok(Err(_)) => return refuse(plain(StatusCode::BAD_REQUEST, "Bad WebSocket request\n")),
        Err(error) => {
            let mut reply = plain(
                StatusCode::from_u16(error.status()).unwrap_or(StatusCode::BAD_REQUEST),
                "Bad WebSocket request\n",
            );
            if error == HandshakeError::UnsupportedVersion {
                reply
                    .headers_mut()
                    .insert("sec-websocket-version", HeaderValue::from_static("13"));
            }
            return refuse(reply);
        }
    };
    let Some(conn) = shared.page.open() else {
        let mut reply = plain(StatusCode::SERVICE_UNAVAILABLE, "Too many connections\n");
        reply
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        return refuse(reply);
    };
    let opened = Instant::now();
    let pending = hyper::upgrade::on(request);
    let shared = shared.clone();
    tokio::spawn(async move {
        match pending.await {
            Ok(upgraded) => socket::serve(shared, conn, TokioIo::new(upgraded), opened).await,
            Err(_) => shared.page.close(conn.id, &shared.service),
        }
    });
    let mut response = Response::new(Full::new(Bytes::new()));
    *response.status_mut() = StatusCode::SWITCHING_PROTOCOLS;
    let headers = response.headers_mut();
    headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
    headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
    headers.insert(header::SEC_WEBSOCKET_ACCEPT, accept);
    response
}
