//! Retake: record real LLM API exchanges into take files and replay them
//! deterministically, for any language or SDK.
//!
//! Module map:
//! - [`cli`], [`app`]: the `retake record` / `retake replay` commands.
//! - [`proxy`], [`headers`], [`child`]: the local proxy and the wrapped command.
//! - [`exchange`]: the data passed between the proxy, the take store and the matcher.
//! - [`take`] (ADR 0001–0003) and [`matcher`] (ADR 0007–0008): interfaces whose
//!   production implementations are hand-written by the project owner.

pub mod app;
pub mod child;
pub mod cli;
pub mod exchange;
pub mod guard;
pub mod headers;
pub mod matcher;
pub mod proxy;
pub mod take;
