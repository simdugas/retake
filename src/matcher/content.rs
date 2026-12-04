//! Production content matcher (ADR 0007, 0008).
//!
//! **To be hand-written by the project owner.** Every method is a `todo!()` stub; the
//! contract each must honour is documented on [`crate::matcher::Matcher`].

use super::{Matched, Matcher, MatcherReport, NoMatch};
use crate::exchange::Request;
use crate::take::Take;

/// The matcher the `retake` binary uses.
#[derive(Debug)]
pub struct ContentMatcher {}

impl ContentMatcher {
    /// A [`crate::matcher::MatcherCtor`].
    pub fn build(_take: Take) -> anyhow::Result<Box<dyn Matcher>> {
        todo!("owner: index the take's exchanges and run load-time checks (ADR 0007, 0008 #16)")
    }
}

impl Matcher for ContentMatcher {
    fn find(&mut self, _request: &Request) -> Result<Matched, NoMatch> {
        todo!(
            "owner: content matching over unused exchanges (ADR 0007 #4-#8, #10, #13-#16; ADR 0008)"
        )
    }

    fn finish(&mut self) -> MatcherReport {
        todo!("owner: report unused exchanges and rule-dependent matches (ADR 0007 #9, 0008 #17)")
    }
}
