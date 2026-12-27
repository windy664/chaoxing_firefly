//! lumen-openai — an OpenAI-compatible gateway for a session-based campus AI
//! chat service.
//!
//! The upstream is deliberately described generically: hosts, credentials and
//! cookies come from the environment, and the repository contains no account
//! identifiers.

pub mod auth;
pub mod config;
pub mod error;
pub mod models;
pub mod openai;
pub mod server;
pub mod sessions;
pub mod sse;
pub mod upstream;
pub mod util;

pub use config::Config;
pub use error::ApiError;
pub use server::{router, AppState};
