//! UI test support (debug builds with `SHELL_PROJECTION_SMOKE=<root>` only;
//! none of this exists in a release build). The headless-browser driver
//! (`scripts/gui-frontend.cjs`) runs the desktop's GUI scenarios against this
//! server:
//!
//! - the served `index.html` loads `/__smoke/prelude.js` right after the
//!   transport; the prelude defines `window.__smokeReport`/`__smokeProgress`
//!   (as `src-tauri/src/smoke_progress.js` does over the native commands) and,
//!   once the page has loaded, adds `/__smoke/scenario.js` (the same bundle the
//!   desktop evaluates, from `service::smoke::scenario_script`);
//! - `POST /__smoke/progress` appends a line to `<root>/progress.log`;
//! - `POST /__smoke/report` writes `<root>/result.json` and ends the server as
//!   the desktop's `smoke_report` ends the app: with `ok` and
//!   `verify_exit_flush` through the exit handshake (the same sequence SIGINT
//!   starts; the exit code is 1 if the page did not finish the flush),
//!   otherwise at once with 0 or 1;
//! - `POST /__smoke/drop-socket` cuts the controller's socket without a close
//!   frame (a lost connection, not a shutdown).
//!
//! None of these routes needs the token or the lease. Every one passes the
//! server's Host check; the POST routes also need the exact Origin.
use crate::{auth::HeaderLookup, server::Shared};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::Incoming,
    header::{self, HeaderValue},
};
use serde_json::Value;
use std::{path::Path, sync::Arc};

const PRELUDE: &str = include_str!("smoke_prelude.js");
/// Where the prelude goes in `index.html`: right after the transport, before
/// `bridge.js`, so it sees load failures of everything after it.
const ANCHOR: &str = r#"<script src="transport-web.js"></script>"#;
const PRELUDE_TAG: &str = r#"<script src="/__smoke/prelude.js"></script>"#;
const MAX_PROGRESS: usize = 16 * 1024;
const MAX_REPORT: usize = 1024 * 1024;

type Reply = Response<Full<Bytes>>;

/// The test root, when this run injects the scenarios. A `demo-mode` marker
/// keeps the UI free of them, as on the desktop.
fn root(shared: &Shared) -> Option<&Path> {
    shared
        .service
        .test_root()
        .filter(|root| !root.join("demo-mode").exists())
}

/// Whether `path` is a smoke route of this run.
pub(crate) fn wants(shared: &Shared, path: &str) -> bool {
    path.starts_with("/__smoke/") && shared.service.test_root().is_some()
}

/// `index.html` with the prelude tag, or `None` outside test runs.
pub(crate) fn index(shared: &Shared, html: &[u8]) -> Option<Bytes> {
    root(shared)?;
    let html = std::str::from_utf8(html).ok()?;
    if html.matches(ANCHOR).count() != 1 {
        return None;
    }
    Some(Bytes::from(html.replacen(
        ANCHOR,
        &format!("{ANCHOR}{PRELUDE_TAG}"),
        1,
    )))
}

fn reply(status: StatusCode, content_type: &'static str, body: impl Into<Bytes>) -> Reply {
    let mut response = Response::new(Full::new(body.into()));
    *response.status_mut() = status;
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}
fn status(status: StatusCode) -> Reply {
    reply(status, "text/plain; charset=utf-8", Bytes::new())
}

/// Answer a smoke route (the caller has checked the request target and Host).
pub(crate) async fn handle(shared: &Arc<Shared>, request: Request<Incoming>) -> Reply {
    let Some(root) = root(shared).map(Path::to_path_buf) else {
        return status(StatusCode::NOT_FOUND);
    };
    let path = request.uri().path().to_owned();
    let post = request.method() == Method::POST;
    if !post && request.method() != Method::GET {
        return status(StatusCode::METHOD_NOT_ALLOWED);
    }
    if post
        && shared
            .loopback
            .check_origin(&request.headers().all_values("origin"))
            .is_err()
    {
        return status(StatusCode::FORBIDDEN);
    }
    match (post, path.as_str()) {
        (false, "/__smoke/prelude.js") => reply(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            Bytes::from_static(PRELUDE.as_bytes()),
        ),
        (false, "/__smoke/scenario.js") => reply(
            StatusCode::OK,
            "text/javascript; charset=utf-8",
            shell_projection_service::smoke::scenario_script(&root),
        ),
        (true, "/__smoke/progress") => match body(request, MAX_PROGRESS).await {
            Some(line) => {
                shared.service.test_log(&String::from_utf8_lossy(&line));
                status(StatusCode::NO_CONTENT)
            }
            None => status(StatusCode::PAYLOAD_TOO_LARGE),
        },
        (true, "/__smoke/report") => {
            let Some(bytes) = body(request, MAX_REPORT).await else {
                return status(StatusCode::PAYLOAD_TOO_LARGE);
            };
            let Ok(result) = serde_json::from_slice::<Value>(&bytes) else {
                return status(StatusCode::BAD_REQUEST);
            };
            match report(shared, &root, &result) {
                Ok(()) => status(StatusCode::NO_CONTENT),
                Err(_) => status(StatusCode::INTERNAL_SERVER_ERROR),
            }
        }
        (true, "/__smoke/drop-socket") => {
            if shared.page.drop_controller() {
                shared.service.test_log("smoke: controller socket dropped");
                status(StatusCode::NO_CONTENT)
            } else {
                status(StatusCode::CONFLICT)
            }
        }
        _ => status(StatusCode::NOT_FOUND),
    }
}

async fn body(request: Request<Incoming>, limit: usize) -> Option<Bytes> {
    Limited::new(request.into_body(), limit)
        .collect()
        .await
        .ok()
        .map(|collected| collected.to_bytes())
}

/// The desktop's `smoke_report`: write the result, then end the server.
fn report(shared: &Shared, root: &Path, result: &Value) -> std::io::Result<()> {
    let ok = result["ok"] == true;
    shared.service.test_log(&format!("report ok={ok}"));
    std::fs::write(
        root.join("result.json"),
        serde_json::to_vec_pretty(result).map_err(std::io::Error::other)?,
    )?;
    if ok && result["verify_exit_flush"] == true {
        shared.exit.end_after_flush();
    } else {
        shared.service.mark_closing();
        shared.exit.end_now(if ok { 0 } else { 1 });
    }
    Ok(())
}
