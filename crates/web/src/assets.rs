//! The UI files embedded by `build.rs`: `dist-web/*` (with the transport script
//! inserted into `index.html`) and `/transport-web.js`. Empty when the UI was
//! not built; the server then answers 503.
include!(concat!(env!("OUT_DIR"), "/assets.rs"));

pub fn content_type(path: &str) -> &'static str {
    match path.rsplit_once('.').map(|(_, ext)| ext) {
        Some("html") => "text/html; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") | Some("map") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// The content type and bytes of the file served at `path` (exact match; no
/// decoding, so no path can reach outside the table).
pub fn find(path: &str) -> Option<(&'static str, &'static [u8])> {
    ASSETS
        .iter()
        .find(|(name, _)| *name == path)
        .map(|(name, bytes)| (content_type(name), *bytes))
}
