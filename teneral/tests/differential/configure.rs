//! A case's configuration, written into a store of its own.
//!
//! The generic half of a subject: every case carries a `[network]`
//! table because a reply is not a function of the request alone, and
//! what turns that table into something a front-end can answer from
//! is a real store with the operator's own writes in it. That is the
//! same work whichever protocol is being compared, so it is written
//! once here rather than once per subject -- which is also what keeps
//! a second front-end from quietly configuring a network differently
//! from the first.
//!
//! Nothing here is a stand-in. The store is `SqliteStore` in a
//! directory of its own, written through its public operations as an
//! ordinary operator uid, so a case that cannot be configured fails
//! for the same reason an operator's own command would have.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use teneral_dhcp::datapath::UNNAMESPACED;
use teneral_store::{
    Actor, BindingStore, ClientIdentity, Clock, DhcpOptionCode, RecordData, Selector, SelectorKind,
    SqliteStore,
};

use crate::corpus::Configuration;

/// The actor the case's own configuration is written by.
///
/// A peer rather than the daemon: this is the operator's half of the
/// fixture, and a case that recorded its own setup as the front-end
/// would make the front-end's writes indistinguishable from them.
const OPERATOR: Actor = Actor::Peer(1000);

/// Distinguishes the store directories of cases in one run.
static NEXT: AtomicU32 = AtomicU32::new(0);

/// A clock stopped well inside the range a lease time can be added
/// to.
///
/// Stopped rather than real so that a lease configured by the case is
/// still live when the request is answered, however long the run takes
/// and whatever the lease time in the case is.
#[derive(Debug)]
struct Stopped;

impl Clock for Stopped {
    fn unix_seconds(&self) -> i64 {
        1_700_000_000
    }
}

/// A directory holding one case's store, removed when the case ends.
pub struct Directory {
    path: PathBuf,
}

impl Directory {
    pub fn new(label: &str) -> Result<Self, String> {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "teneral-differential-{}-{}-{}",
            label.replace(['/', '.'], "-"),
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path)
            .map_err(|why| format!("cannot make a directory for a store: {why}"))?;

        Ok(Directory { path })
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        // The directory rather than the file: the write-ahead log
        // leaves a `-wal` and a `-shm` beside the database. A failure
        // to clean up is not the case's verdict.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A store in `directory` holding everything `configuration` says.
pub async fn store(
    directory: &Directory,
    configuration: &Configuration,
) -> Result<Arc<SqliteStore>, String> {
    let store = Arc::new(
        SqliteStore::with_clock(directory.path.join("store.sqlite"), Arc::new(Stopped) as _)
            .await
            .map_err(|why| format!("cannot open a store for the case: {why}"))?,
    );
    write(store.as_ref(), configuration).await?;

    Ok(store)
}

/// Write the case's configuration, as an operator would.
async fn write(store: &SqliteStore, configuration: &Configuration) -> Result<(), String> {
    let network = configuration.name.as_str();
    store
        .create_network(&OPERATOR, network)
        .await
        .map_err(|why| format!("cannot create the network {network}: {why}"))?;

    // The lease time and the client-name switch are set rather than
    // assumed, even where the case records the schema's own defaults:
    // a case says what the capture was taken against, and a default
    // that moved would otherwise silently change what every case
    // asserts.
    let read = store
        .read()
        .await
        .map_err(|why| format!("cannot read the store back: {why}"))?;
    let made = read
        .network(network)
        .await
        .map_err(|why| format!("cannot read the network {network}: {why}"))?
        .ok_or_else(|| format!("the network {network} was not there after being created"))?;
    drop(read);
    store
        .update_network(
            &OPERATOR,
            network,
            &made.cursor,
            configuration.lease_seconds,
            configuration.accept_client_names,
        )
        .await
        .map_err(|why| format!("cannot set the lease time of {network}: {why}"))?;

    store
        .attach_interface(&OPERATOR, network, UNNAMESPACED, &configuration.interface)
        .await
        .map_err(|why| {
            format!(
                "cannot attach {} to {network}: {why}",
                configuration.interface
            )
        })?;

    for range in &configuration.ranges {
        store
            .create_address_range(&OPERATOR, network, &range.name, range.first, range.last)
            .await
            .map_err(|why| format!("cannot create the range {}: {why}", range.name))?;
    }

    // The zones before the records, because a record outside every
    // zone is refused inside the transaction that writes it: a record
    // no query could reach is an answer that is silently never given.
    for zone in &configuration.zones {
        store
            .create_zone(&OPERATOR, network, &zone.suffix, zone.ttl_seconds)
            .await
            .map_err(|why| format!("cannot create the zone {}: {why}", zone.suffix))?;
    }

    for record in &configuration.records {
        store
            .create_static_record(
                &OPERATOR,
                network,
                &record.name,
                &RecordData::A(record.address),
            )
            .await
            .map_err(|why| format!("cannot create the record {}: {why}", record.name))?;
    }

    // Through the store's own operation, which parses the value by
    // its code and refuses what the wire could not carry: a case that
    // wrote a row behind that would be a case taken against a
    // configuration no operator could have had.
    for option in &configuration.dhcp_options {
        let code = DhcpOptionCode::from_number(option.code).ok_or_else(|| {
            format!(
                "{} is not a DHCP option code this build serves a configured value for",
                option.code
            )
        })?;
        store
            .set_dhcp_option(&OPERATOR, network, code, &option.value, None)
            .await
            .map_err(|why| format!("cannot configure the DHCP option {code}: {why}"))?;
    }

    for resolver in &configuration.resolvers {
        store
            .create_upstream_resolver(&OPERATOR, network, *resolver)
            .await
            .map_err(|why| format!("cannot add the resolver {resolver}: {why}"))?;
    }

    // In the order the case lists them, which is the order the names
    // were claimed: between two leases holding one name the store
    // gives it to the incumbent, so a list written the other way
    // round would be a different experiment.
    for held in &configuration.leases {
        let identity = identity(&held.mac)?;
        store
            .acquire_lease(
                &OPERATOR,
                network,
                &identity,
                held.address,
                configuration.lease_seconds,
                held.hostname.as_deref(),
            )
            .await
            .map_err(|why| {
                format!(
                    "cannot record {} as held by {} in {network}: {why}",
                    held.address, held.mac
                )
            })?;
    }

    Ok(())
}

/// A client identified by the hardware address an operator would
/// type.
fn identity(mac: &str) -> Result<ClientIdentity, String> {
    let selector = Selector::new(SelectorKind::Mac, mac)
        .map_err(|why| format!("{mac} is not a hardware address an operator could type: {why}"))?;

    ClientIdentity::new()
        .with(selector.kind(), selector.value())
        .map_err(|why| format!("{mac} is not an identity the store will hold: {why}"))
}
