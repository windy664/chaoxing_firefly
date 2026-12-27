//! lumen-openai — an OpenAI-compatible gateway for a session-based campus AI
//! chat service.
//!
//! The OpenAI compatibility layer (`server`, `openai`, `protocol`, `prompt`,
//! `envelope`, `reasoning`, `models`) is ported from the reference gateway.
//! The upstream adapter (`auth`, `upstream`, `firefly`) is specific to this
//! service; hosts, credentials and cookies come from the environment.

pub mod app_config;
pub mod auth;
pub mod config;
pub mod envelope;
pub mod error;
pub mod firefly;
pub mod gateway;
pub mod log;
pub mod models;
pub mod openai;
pub mod prompt;
pub mod protocol;
pub mod reasoning;
pub mod server;
pub mod sessions;
pub mod sse;
pub mod sys;
pub mod upload;
pub mod upstream;
pub mod util;

pub use app_config::Config;
pub use error::ApiError;
