//! Retake: record real LLM API exchanges into take files and replay them
//! deterministically, for any language or SDK.
//!
//! Module map:
//! - [`cli`], [`app`]: the `retake` commands.
//! - [`check`], [`ls`] (ADR 0010 items 6–7): `retake check` and `retake ls`.
//! - [`show`]: `retake show`, a take as a view model rendered for the terminal.
//! - [`escape`] (ADR 0015 item 7): strings from takes, made safe to print.
//! - [`dependents`] (ADR 0007 item 12): test takes using IDs from `_session.take`.
//! - [`finalize`]: end-of-run finalization and `retake finalize` (ADR 0007 item 12).
//! - [`leftovers`]: `retake clean` and `retake init` (ADR 0003 item 5).
//! - [`proxy`], [`headers`], [`child`]: the local proxy and the wrapped command.
//! - [`sse`], [`stream`] (ADR 0004): server-sent events, and recording and replaying
//!   streamed responses.
//! - [`exchange`]: the data passed between the proxy, the take store and the matcher.
//! - [`provider`]: what each provider's API needs, one spec per provider.
//! - [`decompress`] (ADR 0009 item 10): decoding compressed responses while recording.
//! - [`resource`] (ADR 0003 item 9): server-side resources created while recording,
//!   `_resource.take`; [`reap`]: `retake reap`.
//! - [`errors`] (ADR 0003 item 4): account and transient errors while recording.
//! - [`take`] (ADR 0001–0003): take files, JSONL implementation in [`take::jsonl`].
//! - [`matcher`] (ADR 0007, hooks for 0008): replay matching, in [`matcher::content`].
//! - [`staleness`] (ADR 0010 items 4–5): when a take is stale.
//! - [`upgrade`] (ADR 0011 item 3): `retake upgrade`.
//! - [`schema`] (ADR 0012): the JSON Schemas under `schema/`, embedded.

pub mod app;
pub mod check;
pub mod child;
pub mod cli;
pub mod config;
pub mod connection;
pub mod control;
pub mod decompress;
pub mod dependents;
pub mod errors;
pub mod escape;
pub mod exchange;
pub mod finalize;
pub mod guard;
pub mod headers;
pub mod leftovers;
pub mod ls;
pub mod matcher;
pub mod naming;
pub mod provider;
pub mod proxy;
pub mod reap;
pub mod redact;
pub mod resource;
pub mod schema;
pub mod show;
pub mod sse;
pub mod staleness;
pub mod stream;
pub mod take;
pub mod upgrade;
