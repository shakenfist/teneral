//! The subjects: the things in this repository whose bytes a case can
//! be compared against, one per protocol.
//!
//! A subject is not a function from bytes to bytes, and the reason is
//! the whole of why a case carries a `[network]` table. A reply is not
//! a function of the request alone: a DHCP reply's lease time comes
//! from the network and its mask from the prefix the arrival interface
//! holds, and a DNS answer is *entirely* a function of the network --
//! which names it holds, at which addresses, and for how long. A
//! subject that took only a datagram could therefore only ever answer
//! against a configuration nobody had written down, and a rig built on
//! it would be comparing teneral's reply to a question dnsmasq was
//! never asked.
//!
//! So the signature is "this request, against this configuration", and
//! what comes back is the protocol's own reading of its own reply.
//!
//! # Why the reply is a trait and not a struct
//!
//! A DHCPv4 reply and a DNS reply have no field in common. A DHCP
//! reply is a BOOTP message with options, and half of what the corpus
//! has to defend about it is the *addressing*: a reply to a client
//! with no address goes to an address nobody holds yet, in a frame
//! addressed to the hardware address the client does hold. A DNS reply
//! is a message with a flags word, four counts and three record
//! sections, sent back as ordinary unicast UDP between two addresses
//! that both exist -- so there is nothing below the IP layer worth
//! carrying and nothing about the addressing to assert.
//!
//! What they do have in common is the *shape* of a comparison: fields
//! that must match the capture, fields that must differ, and
//! agreements that must hold within one reply. That shape is in
//! `compare.rs` and is generic; the fields are behind [`Reply`], and
//! each protocol's are its own.
//!
//! # What is not here
//!
//! The socket, for DHCP. A reply leaves by one of three paths and two
//! of them need a privilege this test target does not have, so the rig
//! asks the send path for its choice of delivery, which is a value.
//! The DNS subject does bind one, on loopback, because its answer is
//! what came back out of a real `hickory-server` with a real catalog
//! over a real store -- see `dns.rs`.

use crate::corpus::Configuration;

/// Something that answers a captured request the way teneral does.
pub struct Subject {
    /// The protocol a case's `protocol` has to match.
    pub protocol: &'static str,
    /// What teneral does with the captured request, against the
    /// configuration the capture was taken under.
    pub answer: fn(&Configuration, &[u8]) -> Result<Answered, String>,
}

/// What teneral did.
pub enum Answered {
    /// It replied, and the value reads that reply field by field.
    Sent(Box<dyn Reply>),
    /// It put nothing on the wire, for the reason given.
    ///
    /// A silence is an answer and is compared as one: a refused
    /// datagram, a message this front-end does not serve, and a
    /// message the protocol specifies no reply to are all silences,
    /// and the reason is carried so that a case naming the wrong one
    /// can be told apart from a case that is right.
    Silent(String),
}

/// One protocol's reply, read beside the captured one.
///
/// Every method takes the captured reply as bytes rather than as a
/// decoded value, because what a case asserts on is the capture's
/// bytes: each implementation reads them apart with its own reader,
/// which is the same reader a failure message quotes.
pub trait Reply {
    /// How `name` differs between the capture and teneral's reply, or
    /// `None` where it does not differ.
    ///
    /// `Err` where `name` is not a field of this protocol at all, or
    /// cannot be asserted on this reply -- both of which are a fault
    /// in the case rather than in the code, and are reported as one.
    fn difference(&self, name: &str, captured: &[u8]) -> Result<Option<String>, String>;

    /// Whether the agreement `name` holds within teneral's own reply.
    fn agreement(&self, name: &str) -> Result<(), String>;

    /// Whether it holds within the captured reply.
    ///
    /// Asserted of both, because an agreement is a statement a reply
    /// makes about itself: a case uses one where teneral legitimately
    /// chose a different value from the reference, and such a case is
    /// worth nothing unless it holds of the measured bytes too.
    fn agreement_in_capture(&self, name: &str, captured: &[u8]) -> Result<(), String>;

    /// A line describing teneral's reply, printed on every run.
    ///
    /// The decoded rendering beside the bytes: a reader of a passing
    /// run sees what teneral answered without decoding hex, and a
    /// reader of a failing one sees it beside the capture's.
    fn rendering(&self) -> String;
}

/// Every subject the rig can compare against, by protocol.
pub const SUBJECTS: &[Subject] = &[
    Subject {
        protocol: "dhcpv4",
        answer: crate::dhcpv4::answer,
    },
    Subject {
        protocol: "dns",
        answer: crate::dns::answer,
    },
];

/// The subject for a protocol, if one is registered.
pub fn find(protocol: &str) -> Option<&'static Subject> {
    SUBJECTS.iter().find(|subject| subject.protocol == protocol)
}

/// Every protocol a case may name, for the message a case naming
/// something else gets.
pub fn registered() -> Vec<&'static str> {
    SUBJECTS.iter().map(|subject| subject.protocol).collect()
}
