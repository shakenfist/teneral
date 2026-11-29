//! One catalog per network, and the socket is what picks it.
//!
//! Hickory's fall-through is positional: `Catalog::find` walks labels
//! off the query name until it finds an entry, so a catalog holding
//! one network's zone handlers at their suffixes *is* the per-network
//! answer. There is no name-to-network lookup in the path from a
//! datagram to a zone -- a socket is created per served interface, an
//! interface belongs to exactly one network and the store refuses a
//! second claim on it, so the socket carries the network and the
//! catalog is reached rather than chosen.
//!
//! That is a stronger isolation story than the DHCP front-end's, where
//! one decider serves every socket and the network is a parameter it
//! is passed. Here a handler built for one network cannot be asked
//! about another, because the network is not something a caller can
//! supply.
//!
//! # What this reads, and when
//!
//! The zone *list* and the upstream resolvers, once, when the catalog
//! is built. The records in those zones are never read here: each
//! handler reads them per query, which is the point of the arrangement.
//! Two consequences follow and both are deliberate. A zone whose TTL
//! changed, or which was removed altogether, is answered correctly
//! without the catalog being rebuilt -- the handler reads the row per
//! query and a missing row is a refusal. A zone *added* after the
//! catalog was built has no handler until the catalog is rebuilt,
//! because the suffix it would be registered at is the one thing a
//! query has to be routed by before any store read happens. The same
//! bound applies to a resolver added or removed: it is the root entry
//! that changes, and that entry is routing too.
//!
//! # What is in a catalog, and in what order
//!
//! Four kinds of entry, and the order they are registered in is the
//! rule for the two that can collide:
//!
//! 1. The private reverse zones, denied locally and never forwarded.
//! 2. The reverse zone of the arrival interface's own prefix, answered
//!    from the store. Registered *after* the private zones so that it
//!    wins where the two are the same name -- an interface on a /8 of
//!    RFC1918 space has exactly that collision -- because its answer is
//!    the specific one and theirs is the catch-all.
//! 3. One handler per zone the network publishes, at its suffix. Last
//!    of the three, so a zone an operator created whose suffix is a
//!    reverse name -- `0.0.10.in-addr.arpa` as a zone of its own -- is
//!    what answers for it. Explicit configuration beating a derivation
//!    is the right way round for a collision nobody is likely to
//!    produce.
//! 4. The root: the single-label guard and the forwarder behind it,
//!    and only where the network has upstream resolvers.
//!
//! Routing is positional, so this list is also the precedence: hickory
//! walks labels off the query name until it finds an entry, which means
//! a longer name always wins and nothing has to be compared.

use std::sync::Arc;

use hickory_server::proto::rr::{LowerName, Name};
use hickory_server::zone_handler::{Catalog, ZoneHandler};
use teneral_store::BindingStore;

use crate::error::Result;
use crate::handler::StoreZoneHandler;
use crate::prefix::{Prefix, private_reverse_zones};
use crate::reverse::{PrivateReverseZoneHandler, ReverseZoneHandler};
use crate::upstream::{forwarder_for, root_entry};

/// A catalog answering for every zone `network` publishes, for the
/// reverse names of `prefix`, and for whatever `network` forwards.
///
/// A network publishing no zones and forwarding nowhere answers REFUSED
/// for every name but the reverse names of its own prefix. That is the
/// correct answer and not a degenerate one: such a network is
/// authoritative for nothing it was configured with and recursive for
/// nothing, so there is no forward name it can honestly answer -- while
/// the addresses on its own interface are still its own name space,
/// which is why the reverse zone is registered whether anything is
/// configured or not.
///
/// `prefix` is the arrival interface's, read from the interface rather
/// than from the store. It is a parameter of this call rather than of
/// the network because that is what it is: one network may be served on
/// more than one interface, and which addresses are directly reachable
/// is a property of the socket a datagram arrived on.
///
/// The zones are registered one entry per suffix, each with its own
/// handler. A network publishing both `lan` and `guest.lan` therefore
/// has two entries, and `host.guest.lan` reaches the deeper one
/// because that is the first entry the label walk finds -- which is
/// the same "most specific wins" rule the store applies when it
/// decides which zone a record was written into, arrived at by a
/// different mechanism rather than restated.
///
/// A zone whose SOA names cannot be derived fails the whole call rather
/// than being left out of the catalog. The store accepts a suffix up to
/// the wire limit and the mail box in an SOA is that suffix with eleven
/// more octets in front of it, so a very long suffix is configurable
/// and not serveable. Skipping it would be a zone an operator created,
/// that the API lists, and that silently answers nothing -- so the
/// caller is told, and what to do about it is the caller's to decide.
pub async fn catalog_for(
    store: &Arc<dyn BindingStore>,
    network: &str,
    prefix: Prefix,
) -> Result<Catalog> {
    let (zones, resolvers) = {
        let view = store.read().await?;
        let zones = view.zones(network).await?;
        let resolvers = view.upstream_resolvers(network).await?;

        (zones, resolvers)
    };

    let mut catalog = Catalog::new();

    // The private spaces first, so that the interface's own reverse
    // zone can overwrite one of these keys rather than be overwritten
    // by it.
    for zone in private_reverse_zones()? {
        catalog.upsert(
            zone.clone(),
            vec![Arc::new(PrivateReverseZoneHandler::new(zone)) as Arc<dyn ZoneHandler>],
        );
    }

    let reverse = ReverseZoneHandler::new(Arc::clone(store), network, prefix)?;
    let origin: LowerName = ZoneHandler::origin(&reverse).clone();
    catalog.upsert(origin, vec![Arc::new(reverse) as Arc<dyn ZoneHandler>]);

    for zone in &zones {
        let handler = StoreZoneHandler::new(Arc::clone(store), zone)?;
        // Cloned rather than borrowed, because `upsert` takes the key
        // by value and the handler is moved into the catalog in the
        // same statement.
        let origin: LowerName = ZoneHandler::origin(&handler).clone();
        catalog.upsert(origin, vec![Arc::new(handler) as Arc<dyn ZoneHandler>]);
    }

    // And the root, only where there is something to forward to. A
    // network with no resolvers gets no root entry at all, so a name no
    // zone of its own covers reaches no handler and the catalog refuses
    // it -- which is the answer, not a gap. One forwarder, built here
    // from this network's own rows and reachable from this catalog
    // alone: the resolver inside it holds a cache, and a cache two
    // networks could reach would answer a split-horizon name out of
    // whichever network asked first.
    if let Some(forwarder) = forwarder_for(network, &resolvers)? {
        catalog.upsert(LowerName::new(&Name::root()), root_entry(forwarder));
    }

    Ok(catalog)
}
