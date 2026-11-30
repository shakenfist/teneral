//! Why a zone could not be made ready to answer from.
//!
//! The line between this and a refusal on the wire is the same line
//! the DHCP front-end draws. A query for a name nothing holds, a type
//! the name does not carry, a name outside every zone -- each of those
//! is an *answer*, reached successfully, and it leaves here as a
//! response code rather than as an error. What is in this enum is the
//! store failing to answer at all and a configured value no reply can
//! be built from, and neither is something a stranger on the wire can
//! provoke.

use std::fmt;

/// The result of asking this crate to build something.
pub type Result<T> = std::result::Result<T, Error>;

/// Why a zone handler or a catalog could not be built.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The store would not answer.
    ///
    /// Reported rather than absorbed, including the cross-network
    /// refusal: a store that declined to hand over a row because it
    /// belonged to another network has found the failure this project
    /// exists to prevent, and a front-end that turned that into an
    /// empty answer would have hidden it.
    Store(teneral_store::Error),

    /// A zone's suffix cannot be carried on the wire as the names an
    /// answer from it needs.
    ///
    /// Configuration rather than traffic. The store refuses a suffix
    /// the wire format cannot carry, so the suffix itself parses; what
    /// can still fail is the derivation, because the mail-box name in
    /// an SOA is the suffix with a label in front of it and that is
    /// four octets longer than the suffix the store accepted.
    Suffix {
        /// The zone's suffix, as the store holds it.
        suffix: String,
        /// What would not parse, and why.
        detail: String,
    },

    /// A served interface's prefix is not one a reverse zone can be
    /// derived from.
    ///
    /// Configuration rather than traffic, like the suffix above: the
    /// prefix is read from the interface the operator asked to serve,
    /// so this is a refusal to start on that interface rather than an
    /// answer to anybody.
    Prefix {
        /// The interface's network address.
        address: std::net::Ipv4Addr,
        /// How many bits of mask it carries.
        length: u8,
        /// Why no reverse zone follows from it.
        detail: String,
    },

    /// A record an operator configured cannot be carried on the wire.
    ///
    /// Configuration rather than traffic, and a case the store's own
    /// write path is meant to have made impossible: it refuses a name
    /// the wire format cannot carry and bounds a text record's strings
    /// to what a character-string can hold. What is left for this
    /// variant is a row that reached the column some other way, and a
    /// query for it answers SERVFAIL with this sentence in the log --
    /// which is the only place an operator could find out that a
    /// record they configured is not being answered.
    Record {
        /// The owner name of the record that would not go on the wire.
        name: String,
        /// What about it would not, and why.
        detail: String,
    },

    /// A forwarder could not be built from a network's upstream
    /// resolvers.
    ///
    /// The resolvers are store state, so this is a configured value no
    /// forwarder can be made from -- not a failure to reach one. An
    /// upstream that is unreachable is an answer, arriving as SERVFAIL
    /// on the wire, and does not come through here.
    Forwarder {
        /// The network whose resolvers these are.
        network: String,
        /// How many of them there are, because the usual cause is the
        /// shape of the list rather than one entry in it.
        resolvers: usize,
        /// What the library said.
        detail: String,
    },

    /// A forwarder could not be built for one name an operator
    /// excepted from its own zone.
    ///
    /// The same case as [`Error::Forwarder`] one name further in, and
    /// a variant of its own because the name is the thing to report:
    /// a network may have several of these and they are configured
    /// one at a time, so a message naming only the network would not
    /// say which row to look at. Failing the whole catalog rather than
    /// leaving the name out is deliberate -- a name an operator asked
    /// to be sent upstream that was quietly answered from the zone
    /// instead is the silent wrong answer this exception exists to
    /// prevent.
    ForwardedName {
        /// The network the exception was configured in.
        network: String,
        /// The name it covers.
        name: String,
        /// How many resolvers were configured for it.
        resolvers: usize,
        /// What the library said.
        detail: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Store(error) => write!(f, "the store would not answer: {error}"),
            Error::Suffix { suffix, detail } => write!(
                f,
                "the zone {suffix:?} cannot be answered from, because {detail}"
            ),
            Error::Prefix {
                address,
                length,
                detail,
            } => write!(
                f,
                "the prefix {address}/{length} cannot be served, because {detail}"
            ),
            Error::Record { name, detail } => write!(
                f,
                "the record configured at {name:?} cannot be answered, because {detail}"
            ),
            Error::Forwarder {
                network,
                resolvers,
                detail,
            } => write!(
                f,
                "the {resolvers} upstream resolver(s) configured on the network {network:?} \
                 cannot be forwarded to, because {detail}"
            ),
            Error::ForwardedName {
                network,
                name,
                resolvers,
                detail,
            } => write!(
                f,
                "the {resolvers} resolver(s) configured for the name {name:?} in the network \
                 {network:?} cannot be forwarded to, because {detail}"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Store(error) => Some(error),
            // Each of these carries what it was told as text rather
            // than as a source, because what it was told came from a
            // library whose error type is not this crate's to expose.
            Error::Suffix { .. }
            | Error::Prefix { .. }
            | Error::Record { .. }
            | Error::Forwarder { .. }
            | Error::ForwardedName { .. } => None,
        }
    }
}

impl From<teneral_store::Error> for Error {
    fn from(error: teneral_store::Error) -> Self {
        Error::Store(error)
    }
}
