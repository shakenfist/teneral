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
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Store(error) => write!(f, "the store would not answer: {error}"),
            Error::Suffix { suffix, detail } => write!(
                f,
                "the zone {suffix:?} cannot be answered from, because {detail}"
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Store(error) => Some(error),
            Error::Suffix { .. } => None,
        }
    }
}

impl From<teneral_store::Error> for Error {
    fn from(error: teneral_store::Error) -> Self {
        Error::Store(error)
    }
}
