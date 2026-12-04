//! Production JSONL take store (ADR 0001, 0002, 0003).
//!
//! **To be hand-written by the project owner.** Every method is a `todo!()` stub; the
//! contract each must honour is documented on the traits in [`crate::take`].

use super::{Take, TakeHeader, TakeStore, TakeWriter};
use crate::exchange::Exchange;
use std::path::Path;

/// The take store the `retake` binary uses.
#[derive(Debug, Default)]
pub struct JsonlTakeStore;

impl TakeStore for JsonlTakeStore {
    fn create(&self, _path: &Path, _header: &TakeHeader) -> anyhow::Result<Box<dyn TakeWriter>> {
        todo!("owner: open <path>.partial and write the header record (ADR 0001 #4, 0003 #2)")
    }

    fn load(&self, _path: &Path) -> anyhow::Result<Take> {
        todo!("owner: parse a JSONL take into a Take (ADR 0001 #2, #4, #6)")
    }
}

/// An open `<path>.partial` being appended to.
#[derive(Debug)]
pub struct JsonlTakeWriter {}

impl TakeWriter for JsonlTakeWriter {
    fn append(&mut self, _exchange: &Exchange) -> anyhow::Result<()> {
        todo!(
            "owner: append request/response records for one exchange (ADR 0001 #2-#4, 0003 #1, #7)"
        )
    }

    fn finish(self: Box<Self>, _run_exit: i32) -> anyhow::Result<()> {
        todo!("owner: record run_exit and rename .partial to .take (ADR 0002 #6, 0003 #2)")
    }
}
