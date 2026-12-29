//! The conversation: what people write, what it means, and what they are told.
//!
//! A message goes through these in order: `incoming`, `commands`, `answers`,
//! `replies`, `outgoing`.

pub mod answers;
pub mod commands;
mod defang;
pub mod incoming;
pub mod outgoing;
pub mod replies;
pub mod seen;
pub mod text;

pub(crate) use defang::defang;
