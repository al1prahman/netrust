//! netRust — a Linux client for IDLIX, written in Rust.
//!
//! `api` talks to api.idlixku.com with a browser UA and a cookie session;
//! `history` keeps local progress so "Lanjut Tonton" has something to resume.

pub mod api;
pub mod history;

pub use api::WEB_UA;
