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
//! The zone *list*, once, when the catalog is built. The records in
//! those zones are never read here: each handler reads them per query,
//! which is the point of the arrangement. Two consequences follow and
//! both are deliberate. A zone whose TTL changed, or which was removed
//! altogether, is answered correctly without the catalog being rebuilt
//! -- the handler reads the row per query and a missing row is a
//! refusal. A zone *added* after the catalog was built has no handler
//! until the catalog is rebuilt, because the suffix it would be
//! registered at is the one thing a query has to be routed by before
//! any store read happens.

use std::sync::Arc;

use hickory_server::proto::rr::LowerName;
use hickory_server::zone_handler::{Catalog, ZoneHandler};
use teneral_store::BindingStore;

use crate::error::Result;
use crate::handler::StoreZoneHandler;

/// A catalog answering for every zone `network` publishes.
///
/// A network publishing no zones gets an empty catalog, which answers
/// REFUSED for everything. That is the correct answer and not a
/// degenerate one: a network with no zones and no upstream resolvers
/// is authoritative for nothing and recursive for nothing, so there is
/// no name it can honestly answer.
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
pub async fn catalog_for(store: &Arc<dyn BindingStore>, network: &str) -> Result<Catalog> {
    let zones = store.read().await?.zones(network).await?;

    let mut catalog = Catalog::new();
    for zone in &zones {
        let handler = StoreZoneHandler::new(Arc::clone(store), zone)?;
        // Cloned rather than borrowed, because `upsert` takes the key
        // by value and the handler is moved into the catalog in the
        // same statement.
        let origin: LowerName = ZoneHandler::origin(&handler).clone();
        catalog.upsert(origin, vec![Arc::new(handler) as Arc<dyn ZoneHandler>]);
    }

    Ok(catalog)
}
