//! Making the libraries' events visible, minimally and on purpose.
//!
//! The DNS front-end and the library beneath it report through
//! `tracing` rather than by writing to standard error, which is right
//! for a library: where a daemon's diagnostics go is the daemon's
//! choice. The consequence is that without a subscriber installed
//! those events go nowhere at all -- a SERVFAIL reported because the
//! store would not answer costs an atomic load and is then discarded.
//!
//! So this installs one, and it is **deliberately minimal**: one line
//! per event on standard error, through the same [`log`] every other
//! line of this daemon's output goes through, with no timestamps, no
//! spans, no filtering an operator can configure and no per-target
//! levels. Choosing a logging framework belongs with how the daemon is
//! packaged -- a unit file capturing standard error into the journal
//! already supplies the timestamps and the filtering -- and that is a
//! later decision than making an event visible at all. What is here is
//! the smallest thing that stops a diagnostic being silently dropped,
//! and the reason it is not `tracing-subscriber` is that pulling a
//! formatting, filtering and span-storage stack into this tree to
//! print one line a failure is a dependency that would have to be
//! justified to `cargo deny` and could not be.
//!
//! # What is reported
//!
//! Warnings and errors. Nothing below them, which is not thrift
//! either: the library beneath this one reports a line per query at
//! `debug` and a line per connection at `info`, so passing those
//! through would turn this daemon's standard error into a query log
//! that nobody asked for and that would bury every line that is a
//! fault.

use std::fmt;

use tracing::field::{Field, Visit};
use tracing::{Event, Level, Metadata, Subscriber, span};

use crate::serve::log;

/// Install the subscriber, for the whole process.
///
/// Called once, by the daemon. The client subcommands do not install
/// one: each is one call and a printing of the answer, and a library
/// event during one would be a line between the answer and the
/// prompt.
pub fn install() -> Result<(), Box<dyn std::error::Error>> {
    tracing::subscriber::set_global_default(Lines { emit: log })
        .map_err(|error| format!("installing the event subscriber: {error}").into())
}

/// A subscriber that writes each event as one line and keeps nothing.
///
/// `emit` is a function pointer rather than a call to [`log`] so that
/// a test can read what would have been written. There is no state
/// beyond it, which is what makes every span method below a
/// no-operation rather than an omission: a span is a scope an event
/// happens inside, and this subscriber reports events and not scopes.
struct Lines {
    /// Where a line goes.
    emit: fn(&str),
}

impl Subscriber for Lines {
    /// Warnings and errors, for the reason in this module's note.
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        *metadata.level() <= Level::WARN
    }

    /// One identifier for every span there will ever be.
    ///
    /// Spans are not reported, so nothing distinguishes two of them
    /// and the identifier is a formality the trait requires. It may
    /// not be zero, which `tracing` reserves.
    fn new_span(&self, _span: &span::Attributes<'_>) -> span::Id {
        span::Id::from_u64(1)
    }

    fn record(&self, _span: &span::Id, _values: &span::Record<'_>) {}

    fn record_follows_from(&self, _span: &span::Id, _follows: &span::Id) {}

    fn event(&self, event: &Event<'_>) {
        (self.emit)(&line_of(event));
    }

    fn enter(&self, _span: &span::Id) {}

    fn exit(&self, _span: &span::Id) {}
}

/// One event as one line: its target, its message, and its fields.
///
/// The target first because an event from a library beneath this
/// daemon is worth telling from one of the daemon's own lines, and the
/// fields after the message because the message is the sentence and
/// the fields are what it was about.
fn line_of(event: &Event<'_>) -> String {
    let mut fields = Fields::default();
    event.record(&mut fields);

    let mut line = format!("{}: {}", event.metadata().target(), fields.message);
    if !fields.rest.is_empty() {
        line.push_str(" (");
        line.push_str(&fields.rest);
        line.push(')');
    }

    line
}

/// An event's fields, gathered as text.
#[derive(Default)]
struct Fields {
    /// The event's message, which `tracing` records as a field called
    /// `message`.
    message: String,
    /// Every other field, as `name=value`, comma separated.
    rest: String,
}

impl Visit for Fields {
    /// Every value, however it was recorded.
    ///
    /// The one method implemented, because the others default to
    /// calling this one: a string, an integer and a value recorded
    /// for its `Display` all arrive here, the last as a wrapper whose
    /// `Debug` is that `Display`. So this is the whole of the
    /// formatting rather than the fallback for it.
    fn record_debug(&mut self, field: &Field, value: &dyn fmt::Debug) {
        use std::fmt::Write as _;

        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");

            return;
        }

        if !self.rest.is_empty() {
            self.rest.push_str(", ");
        }
        let _ = write!(self.rest, "{}={value:?}", field.name());
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use super::Lines;

    /// What the test subscriber wrote.
    ///
    /// A static because the sink is a function pointer, which is what
    /// keeps the subscriber free of state of its own: the alternative
    /// was a generic parameter on it, for the tests below.
    static WRITTEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

    /// Held by each test for as long as it runs.
    ///
    /// Tests are threads of one process and the sink above is shared,
    /// so without this a test would be reading its own lines out of
    /// another test's. `with_default` keeps the *subscriber* to one
    /// thread; the sink it writes through is this module's.
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

    fn capture(line: &str) {
        WRITTEN
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(line.to_owned());
    }

    /// Take the sink, emptied, for this test alone.
    fn alone() -> MutexGuard<'static, ()> {
        let guard = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
        WRITTEN
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();

        guard
    }

    fn written() -> Vec<String> {
        WRITTEN
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    #[test]
    fn an_event_becomes_one_line_naming_its_target_message_and_fields() {
        // The shape of the one event this daemon's libraries emit
        // today: a SERVFAIL with the network and the zone it was
        // about. The assertion is that the network reaches standard
        // error, because an event saying only "the store would not
        // answer" would not say which network stopped resolving.
        let _alone = alone();

        tracing::subscriber::with_default(Lines { emit: capture }, || {
            tracing::warn!(
                network = "alpha",
                zone = "lan",
                "answering SERVFAIL: the store would not answer"
            );
        });

        let written = written();
        assert_eq!(written.len(), 1, "{written:?}");
        let line = &written[0];
        assert!(line.contains("answering SERVFAIL"), "{line}");
        assert!(line.contains("network=\"alpha\""), "{line}");
        assert!(line.contains("zone=\"lan\""), "{line}");
        assert!(line.starts_with("teneral::events"), "{line}");
    }

    #[test]
    fn an_event_below_a_warning_is_not_reported() {
        // The library beneath the DNS front-end reports a line per
        // query at debug and a line per connection at info. Passing
        // those through would bury every line that is a fault.
        let _alone = alone();

        tracing::subscriber::with_default(Lines { emit: capture }, || {
            tracing::info!("a connection was accepted");
            tracing::debug!("a query arrived");
        });

        assert_eq!(written(), Vec::<String>::new());
    }

    #[test]
    fn an_event_with_no_fields_is_still_a_line() {
        let _alone = alone();

        tracing::subscriber::with_default(Lines { emit: capture }, || {
            tracing::error!("something failed");
        });

        let written = written();
        assert_eq!(written.len(), 1, "{written:?}");
        assert!(written[0].ends_with("something failed"), "{}", written[0]);
        assert!(!written[0].contains('('), "{}", written[0]);
    }

    #[test]
    fn a_field_that_is_not_text_is_a_field_like_any_other() {
        // A field that is not text arrives at the same visitor
        // method, which is why that method is the whole of the
        // formatting rather than a fallback for it.
        let _alone = alone();

        tracing::subscriber::with_default(Lines { emit: capture }, || {
            tracing::warn!(count = 3, "a number is a field like any other");
        });

        let written = written();
        assert!(written[0].contains("count=3"), "{}", written[0]);
    }
}
