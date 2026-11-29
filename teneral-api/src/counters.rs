//! What a front-end this crate cannot see has answered.
//!
//! The diagnostics are served here, and the DNS front-end is in a
//! crate that does not depend on this one -- a front-end is a consumer
//! of the store and not of the control plane, and a dependency the
//! other way round would put the layers in a cycle. So the counters
//! live here, where the answer is assembled, and the daemon hands the
//! same value to both halves: the front-end counts into it and this
//! crate reads it.
//!
//! That is also why they are here rather than in the DNS library's own
//! metrics feature, which stays off. A counter exported by a library
//! and read by nothing is a dependency with no consumer, and the
//! diagnostics are where an operator already asks a running daemon
//! anything.
//!
//! # What a zero means
//!
//! Three of the four count what a *serving* daemon has answered, so
//! zero means nothing has been served rather than nothing has gone
//! wrong: a daemon started with no DNS interface reports zero for all
//! of them and is working exactly as asked. The fourth is the
//! opposite, and the difference matters when one is read: an answer
//! given for a name outside the serving network's own name space
//! cannot happen in a correct system, so its count is an alarm whose
//! one non-zero reading needs no baseline to interpret.

use std::sync::atomic::{AtomicU64, Ordering};

/// What the DNS front-end has done with the queries that reached it.
///
/// Atomics rather than a lock, because every one of these is
/// incremented on the datapath of a protocol whose query rate is
/// orders of magnitude above the one the rest of this daemon serves,
/// and because nothing reads two of them together: the diagnostics
/// print four numbers rather than a consistent snapshot of four, and a
/// reading taken while a query is being answered is one query out of
/// date in exactly the way every counter is.
///
/// `Relaxed` throughout. There is no other memory these orderings
/// would publish or acquire -- the value is the count and nothing is
/// guarded by it -- so a stronger ordering would buy a barrier per
/// answer and no property.
#[derive(Debug, Default)]
pub struct DnsCounters {
    /// Queries answered from a network's own zones, forward or
    /// reverse, without leaving the box.
    answered_authoritatively: AtomicU64,
    /// Queries handed to the serving network's upstream resolvers.
    forwarded: AtomicU64,
    /// Queries refused: outside every zone of a network that forwards
    /// nowhere.
    refused: AtomicU64,
    /// Answers given authoritatively for a name outside the serving
    /// network's own name space. The alarm; see the module's note.
    from_another_network: AtomicU64,
}

impl DnsCounters {
    /// A fresh set, every count at nought.
    pub fn new() -> Self {
        Self::default()
    }

    /// Count a query answered from a network's own zones.
    pub fn answered_authoritatively(&self) {
        self.answered_authoritatively
            .fetch_add(1, Ordering::Relaxed);
    }

    /// Count a query handed to a network's upstream resolvers.
    pub fn forwarded(&self) {
        self.forwarded.fetch_add(1, Ordering::Relaxed);
    }

    /// Count a query refused.
    pub fn refused(&self) {
        self.refused.fetch_add(1, Ordering::Relaxed);
    }

    /// Count an answer given for a name outside the serving network's
    /// own name space, which is a defect in teneral rather than a
    /// misconfiguration.
    pub fn from_another_network(&self) {
        self.from_another_network.fetch_add(1, Ordering::Relaxed);
    }

    /// The four counts, as the diagnostics report them.
    pub fn read(&self) -> DnsCounts {
        DnsCounts {
            answered_authoritatively: self.answered_authoritatively.load(Ordering::Relaxed),
            forwarded: self.forwarded.load(Ordering::Relaxed),
            refused: self.refused.load(Ordering::Relaxed),
            from_another_network: self.from_another_network.load(Ordering::Relaxed),
        }
    }
}

/// One reading of [`DnsCounters`].
///
/// A value rather than four getters, so that the handler that fills a
/// diagnostics message reads the counters in one place and cannot
/// report three of the four.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DnsCounts {
    /// Queries answered from a network's own zones.
    pub answered_authoritatively: u64,
    /// Queries forwarded to a network's upstream resolvers.
    pub forwarded: u64,
    /// Queries refused.
    pub refused: u64,
    /// Answers given for a name outside the serving network's own name
    /// space.
    pub from_another_network: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_set_of_counters_reads_as_nothing_served() {
        // The reading a daemon with no DNS interface gives, which is
        // what makes a zero here mean "nothing was served" rather than
        // "nothing went wrong".
        assert_eq!(DnsCounters::new().read(), DnsCounts::default());
    }

    #[test]
    fn each_count_moves_on_its_own() {
        let counters = DnsCounters::new();

        counters.answered_authoritatively();
        counters.answered_authoritatively();
        counters.forwarded();
        counters.refused();
        counters.from_another_network();

        let read = counters.read();
        assert_eq!(read.answered_authoritatively, 2);
        assert_eq!(read.forwarded, 1);
        assert_eq!(read.refused, 1);
        assert_eq!(read.from_another_network, 1);
    }
}
