//! netRust — a Linux client for IDLIX, written in Rust.
//!
//! `api` talks to api.idlixku.com with a browser UA and a cookie session;
//! `playback` walks the gate → claim → redeem chain and keeps the signed
//! playlist alive; `history` keeps local progress so "Lanjut Tonton" has
//! something to resume.

pub mod api;
pub mod history;
pub mod playback;

pub use api::WEB_UA;
