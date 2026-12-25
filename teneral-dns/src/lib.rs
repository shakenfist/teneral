//! Teneral's DNS front-end: a network's own names, answered from the
//! binding store.
//!
//! # A query is a store read
//!
//! The obvious way to serve a zone with `hickory-server` is to keep an
//! in-memory zone populated from somewhere and rebuild or patch it as
//! that somewhere changes. This crate does not do that. It implements
//! hickory's `ZoneHandler` trait itself, over a handle on the store,
//! so every answer is read when the query arrives.
//!
//! Three reasons compound into that choice. A front-end holds no
//! per-network state of its own, because the failure this project is
//! organised around is a silently wrong answer and a stale record is
//! exactly that failure with no error anywhere. A lease can be revoked
//! by a single control-API call and a lease is the shortest-lived
//! thing published here, so a cache would put the freshness of an
//! authoritative answer behind the liveness of a subscription. And the
//! DHCP front-end already answers from a store read per request, so
//! two front-ends with opposite caching stories would be two sets of
//! reasoning to maintain, one of which would end up wrong.
//!
//! The cost is a store read per query, which this project measures
//! rather than asserts.
//!
//! # One catalog per network
//!
//! [`catalog_for`] builds a catalog holding one handler per zone the
//! network publishes, the reverse name space of the arrival interface's
//! prefix, and that network's own forwarder. A socket is created per
//! served interface and an interface belongs to exactly one network, so
//! the socket carries the network: there is no lookup between a
//! datagram and a zone that could choose wrongly. See [`catalog`] for
//! what that reads and when.
//!
//! The forwarder is the one piece of this that would leak between
//! networks without being asked to, and it does so twice over. The
//! resolver inside it holds a cache keyed by name, so there is one
//! forwarder per network, built from that network's own rows, and
//! nothing here holds one two networks can reach: [`upstream`] says
//! why that is the whole of that argument. And its upstream sockets
//! decide which resolver a configured address actually names, because
//! an address names one resolver per network namespace; every
//! forwarder therefore creates its sockets through
//! [`UpstreamSockets`], a handle on the namespace the query arrived
//! in. See [`runtime`], which is where a measured cross-network leak
//! is described.
//!
//! # What is answered
//!
//! Forward address queries for the names a network publishes -- a
//! record an operator wrote, a binding's host name, and the name a
//! client asked to be called -- with the precedence between the three
//! applied by the store rather than here. A name inside a zone that
//! nothing holds is an authoritative NXDOMAIN and is never forwarded.
//! A type a held name does not carry is NOERROR with an empty answer
//! section and the zone's SOA in the authority section, because
//! NXDOMAIN would make a client give up on every type at once.
//!
//! Reverse queries for the addresses the arrival interface serves, out
//! of the same three sources asked from the other side, and never
//! forwarded -- whether or not anything holds the address. See
//! [`reverse`].
//!
//! # What is forwarded, and what is not
//!
//! Everything else, where the network has upstream resolvers
//! configured, and nothing at all where it has none: such a network
//! answers REFUSED outside its own zones, which is the true statement
//! and tells a client to use another resolver. Two names are never
//! forwarded even where there is a forwarder: a name of a single label,
//! and a reverse name in private, shared or link-local space that is
//! not this interface's. Both are denied locally.
//!
//! There is a third rule that needs no code. A name inside a zone this
//! network publishes that nothing holds is already an authoritative
//! denial rather than a forward, because the zone handler answers it --
//! so "serve this domain locally and never ask anybody else about it",
//! which the reference implementation has a switch for, is what a
//! per-network zone *is* here. Implementing it twice would be writing
//! the same rule in a second place for it to disagree with the first.
//!
//! # What is not
//!
//! No DNSSEC in either direction: it is absent from the dependency
//! tree rather than switched off. No AAAA and no `ip6.arpa`, which is
//! why the empty-answer case above matters. No zone transfer in either
//! direction. No DNS over TLS, DNS over HTTPS or QUIC, which is what
//! keeps a TLS stack and its crypto provider out of this tree
//! altogether.
//!
//! # What this crate does not depend on
//!
//! `teneral-api`. A front-end is a consumer of the store and not of
//! the control plane, so a dependency the other way round would put
//! the layers in a cycle and make the layer diagram a lie.
//! `cargo tree -p teneral-dns` showing no `teneral-api` is what checks
//! it. What this crate reaches for in the store is read-only as well:
//! a query never creates a record, never extends a lease and never
//! writes an event.

pub mod catalog;
pub mod error;
pub mod handler;
pub mod prefix;
pub mod reverse;
pub mod runtime;
pub mod upstream;

pub use catalog::catalog_for;
pub use error::{Error, Result};
pub use handler::StoreZoneHandler;
pub use prefix::Prefix;
pub use reverse::{PrivateReverseZoneHandler, ReverseZoneHandler};
pub use runtime::{UpstreamRuntime, UpstreamSockets};
pub use upstream::{Forwarder, SingleLabelZoneHandler, forwarder_for};

/// The DNS library this front-end is built on, re-exported so that a
/// consumer binding sockets and running a server does not have to
/// declare a second dependency on it -- and, more to the point, cannot
/// end up declaring a different version of it.
pub use hickory_server;

/// The attribute `hickory_server`'s traits are declared with,
/// re-exported for the same reason the library itself is: a consumer
/// implementing one of them -- a request handler that counts what the
/// catalog answered, say -- has to write it with the same macro, and
/// that is the shape of the trait rather than a choice.
pub use async_trait;

#[cfg(test)]
mod behaviour;
#[cfg(test)]
mod test_support;
