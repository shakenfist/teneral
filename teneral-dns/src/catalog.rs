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
//! The zone *list*, the upstream resolvers and the names the network
//! excepts from its own zones, once, when the catalog is built. The
//! records in those zones are never read here: each handler reads them
//! per query, which is the point of the arrangement. Two consequences
//! follow and both are deliberate. A zone whose TTL changed, or which
//! was removed altogether, is answered correctly without the catalog
//! being rebuilt -- the handler reads the row per query and a missing
//! row is a refusal. A zone *added* after the catalog was built has no
//! handler until the catalog is rebuilt, because the suffix it would be
//! registered at is the one thing a query has to be routed by before
//! any store read happens. The same bound applies to a resolver added
//! or removed, and to a forwarded name: in both cases it is which
//! handler a name reaches that changes, and that is routing too.
//!
//! # What is in a catalog, and in what order
//!
//! Five kinds of entry, and the order they are registered in is the
//! rule for the ones that can collide:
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
//! 4. One forwarder per name the network excepts from its zones, at
//!    that name. **This is the only entry that can send a name from
//!    inside the daemon's own name space out to a resolver**, and the
//!    only reason it needs no comparison of its own is the routing
//!    below: such a name is strictly longer than the suffix of the zone
//!    it sits in, because the store refuses a row outside every zone
//!    and a row *at* a zone's apex, so it cannot collide with a zone
//!    entry and cannot be reached by a name it does not cover.
//! 5. The root: the single-label guard and the forwarder behind it,
//!    and only where the network has upstream resolvers.
//!
//! Routing is positional, so this list is also the precedence: hickory
//! walks labels off the query name until it finds an entry, which means
//! a longer name always wins and nothing has to be compared. That is
//! also the whole of the longest-match rule for a forwarded name --
//! the deepest configured name covering a query is the entry its label
//! walk finds first, so there is no matcher here to get wrong, and
//! `_acme-challenge.<host>.<zone>` is not covered by a row at
//! `_acme-challenge.<zone>` for the same reason the reference
//! implementation does not cover it: it is the same first label under a
//! different parent, and a label walk from the query never reaches that
//! entry.

use std::net::Ipv4Addr;
use std::sync::Arc;

use hickory_server::proto::rr::{LowerName, Name};
use hickory_server::zone_handler::{Catalog, ZoneHandler};
use teneral_store::{BindingStore, ForwardName};

use crate::error::Result;
use crate::handler::{StoreZoneHandler, fqdn};
use crate::prefix::{Prefix, private_reverse_zones};
use crate::reverse::{PrivateReverseZoneHandler, ReverseZoneHandler};
use crate::runtime::UpstreamSockets;
use crate::upstream::{forwarder_for, forwarder_for_name, root_entry};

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
/// `server` is that same interface's own address, and it is a second
/// parameter rather than something taken out of `prefix` because the
/// prefix cannot answer for it: [`Prefix::new`] clears the host bits
/// deliberately, so that a prefix built from the interface's address
/// and one built from the network address are the same value. The two
/// are different facts in any case -- one is the set of addresses
/// directly reachable, the other is the host a client is talking to --
/// and it is the second that a zone's own name server record has to
/// name, for the reason [`StoreZoneHandler`] gives.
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
/// `sockets` is the namespace the arrival interface is in, and it is a
/// parameter of this call rather than of the network for the reason
/// `prefix` is: several networks share a namespace, as several
/// networks may share nothing else, so it belongs to the interface a
/// query arrived on. It is what every forwarder in this catalog
/// creates its upstream sockets through, and so what decides which
/// resolver a configured address names -- see [`crate::runtime`].
pub async fn catalog_for(
    store: &Arc<dyn BindingStore>,
    network: &str,
    server: Ipv4Addr,
    prefix: Prefix,
    sockets: &Arc<dyn UpstreamSockets>,
) -> Result<Catalog> {
    let (zones, resolvers, forwarded) = {
        let view = store.read().await?;
        let zones = view.zones(network).await?;
        let resolvers = view.upstream_resolvers(network).await?;
        let forwarded = view.forward_names(network).await?;

        (zones, resolvers, forwarded)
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
        let handler = StoreZoneHandler::new(Arc::clone(store), zone, server)?;
        // Cloned rather than borrowed, because `upsert` takes the key
        // by value and the handler is moved into the catalog in the
        // same statement.
        let origin: LowerName = ZoneHandler::origin(&handler).clone();
        catalog.upsert(origin, vec![Arc::new(handler) as Arc<dyn ZoneHandler>]);
    }

    // The names an operator excepted from those zones, each at its own
    // name and so each deeper than the zone it sits inside. One entry
    // per name rather than one per row: a name sent to two resolvers is
    // two rows and one exception, so the rows are gathered by name
    // first and the forwarder for a name is built from all of them.
    for (name, addresses) in grouped_by_name(&forwarded)? {
        let handler = forwarder_for_name(network, &name, &addresses, sockets)?;
        catalog.upsert(
            LowerName::new(&name),
            vec![Arc::new(handler) as Arc<dyn ZoneHandler>],
        );
    }

    // And the root, only where there is something to forward to. A
    // network with no resolvers gets no root entry at all, so a name no
    // zone of its own covers reaches no handler and the catalog refuses
    // it -- which is the answer, not a gap. One forwarder, built here
    // from this network's own rows and reachable from this catalog
    // alone: the resolver inside it holds a cache, and a cache two
    // networks could reach would answer a split-horizon name out of
    // whichever network asked first.
    if let Some(forwarder) = forwarder_for(network, &resolvers, sockets)? {
        catalog.upsert(LowerName::new(&Name::root()), root_entry(forwarder));
    }

    Ok(catalog)
}

/// The excepted names of one network, each with every resolver
/// configured for it, first seen first.
///
/// The grouping is what makes "one exception, two resolvers" different
/// from "two exceptions". A second `upsert` at one name silently
/// replaces the first, so a loop over the rows would leave a name
/// reaching only whichever of its resolvers came last -- which is
/// exactly the kind of defect that answers every query correctly until
/// one resolver stops responding.
///
/// Every group is searched rather than only the last, although the
/// store returns these ordered by name and then by address and so
/// already adjacent. The fold that relied on that order would have
/// been correct and would have depended on a read's `ORDER BY` for
/// something the read does not promise anybody; a handful of rows make
/// the search free.
fn grouped_by_name(forwarded: &[ForwardName]) -> Result<Vec<(Name, Vec<Ipv4Addr>)>> {
    let mut grouped: Vec<(Name, Vec<Ipv4Addr>)> = Vec::new();

    for row in forwarded {
        let name = fqdn(&row.name)?;

        match grouped.iter_mut().find(|(held, _)| held == &name) {
            Some((_, addresses)) => addresses.push(row.address),
            None => grouped.push((name, vec![row.address])),
        }
    }

    Ok(grouped)
}
