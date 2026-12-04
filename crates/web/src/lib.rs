//! Loopback web server for the Shell Projection UI: the third front end of
//! `shell-projection-service`, next to the desktop app and MCP.
//!
//! - [`server`]: front-end lock, listener on 127.0.0.1, exit sequence.
//! - `http`: embedded UI files, security headers, `GET /ws`, `GET /htmlapp/<cap>`.
//! - `socket`: one WebSocket (auth, `hello`, `claim`, requests, prompt replies).
//! - [`page`]: controller lease, outbound queues, prompts, [`page::WebHost`].
//! - `rpc`: the web router (web-only commands, then `Service::dispatch`).
//! - [`ws`], [`auth`]: the RFC 6455 subset and access-control primitives.
//! - [`config`]: command line and data directory.
//!
//! The wire protocol is the one `src/renderer/transport-web.js` speaks.

mod assets;
pub mod auth;
pub mod config;
mod http;
pub mod page;
mod rpc;
pub mod server;
#[cfg(debug_assertions)]
mod smoke;
mod socket;
pub mod ws;

pub use rpc::pc_list;
pub use server::{Handle, Limits, Server, ServerConfig, StartError, runtime};

/// Whether this build embeds the UI (`dist-web` was built before compiling).
pub fn ui_embedded() -> bool {
    !assets::ASSETS.is_empty()
}
