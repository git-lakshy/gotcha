//! Start with `app`. `chat` handles messages, `saving` turns a shared reel into a
//! filed one, `models` describe it, `db` keeps and finds it. `instagram` and `server`
//! are the ways in and out.

pub mod app;
pub mod chat;
pub mod config;
pub mod db;
pub mod error;
pub mod instagram;
pub mod models;
pub mod saving;
pub mod server;
pub mod types;
