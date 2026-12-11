//! netRust — a Linux client for IDLIX, written in Rust.
//!
//! `api` talks to api.idlixku.com with a browser UA and a cookie session;
//! `playback` walks the gate → claim → redeem chain and keeps the signed
//! playlist alive; `server` exposes the catalog and the HLS stream to the
//! bundled UI; `history` keeps local progress so "Lanjut Tonton" can resume.

pub mod api;
pub mod history;
pub mod playback;
pub mod server;
pub mod turnstile;

pub use api::WEB_UA;
