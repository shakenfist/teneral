//! What the store does, exercised through the interface it publishes.
//!
//! These tests call the trait and nothing else, with two exceptions
//! that are deliberate and marked where they happen: a test that
//! needs a state the interface cannot produce writes it with the
//! engine directly, so that the database can be seen refusing it, and
//! a test that reads the event log does so with the engine because no
//! trait method reads it yet.
//!
//! Every one of them starts from two networks that use the same
//! addresses. One network proves nothing about the property that
//! matters here, and a suite that grew up single-network would be a
//! suite that passes on a store with a cross-network leak in it.

use std::net::Ipv4Addr;

use rusqlite::{Connection, ErrorCode};

use crate::actor::Actor;
use crate::cursor::Cursor;
use crate::error::Error;
use crate::history::{Event, EventKind, History, Retention};
use crate::identity::Epoch;
use crate::model::{
    Binding, ClasslessRoute, DhcpOption, DhcpOptionCode, DhcpOptionValue, Lease, NameAnswer,
    NameOrigin, RecordData, RecordType, StaticRecord,
};
use crate::selector::{ClientIdentity, Selector, SelectorKind};
use crate::store::BindingStore;
use crate::test_support::{
    ALPHA, ALPHA_NAMESPACE, BETA, BETA_NAMESPACE, FIXTURE_NOW, FORWARDED_NAME, IFNAME, OPERATOR,
    POOL, POOL_FIRST, POOL_LAST, SHARED_NAME, TwoNetworks, ZONE_SUFFIX, ZONE_TTL,
};
use crate::tokens::{Caller, Capability, MintedToken, TokenId, TokenScope, TokenStore};

/// An address inside both networks' pools, written once.
fn in_pool(last_octet: u8) -> Ipv4Addr {
    Ipv4Addr::new(10, 0, 0, last_octet)
}

/// One value per selector kind, for a client that presents all five.
///
/// Held in precedence order, so that a test can walk it and say what
/// it expects next without restating the order anywhere.
const PRESENTED: [(SelectorKind, &str); 5] = [
    (SelectorKind::ClientId, "01:de:ad:be:ef"),
    (
        SelectorKind::DuidIaid,
        "00:03:00:01:52:54:00:aa:bb:cc/00:00:00:01",
    ),
    (SelectorKind::Mac, "52:54:00:aa:bb:cc"),
    (SelectorKind::UserClass, "tills"),
    (SelectorKind::VendorClass, "udhcp 1.0"),
];

/// The hardware address the two-network tests bind, written once
/// because the whole point of them is that it is the same one.
const SHARED_MAC: &str = "52:54:00:aa:bb:cc";

/// A selector, for a test that knows its value is well formed.
fn selector(kind: SelectorKind, value: &str) -> Selector {
    Selector::new(kind, value).unwrap()
}

/// A client presenting one attribute.
fn presenting(kind: SelectorKind, value: &str) -> ClientIdentity {
    ClientIdentity::new().with(kind, value).unwrap()
}

/// A client presenting all five.
fn presenting_everything() -> ClientIdentity {
    PRESENTED
        .into_iter()
        .try_fold(ClientIdentity::new(), |identity, (kind, value)| {
            identity.with(kind, value)
        })
        .unwrap()
}

/// Configure a binding and read it back as the store now holds it.
async fn configure(
    fixture: &TwoNetworks,
    network: &str,
    selector: &Selector,
    address: Ipv4Addr,
) -> Binding {
    fixture
        .store
        .create_binding(&OPERATOR, network, selector, address, None)
        .await
        .expect("a binding");

    let view = fixture.store.read().await.unwrap();
    view.binding(network, selector)
        .await
        .unwrap()
        .expect("the binding that was just configured")
}

/// Every event in the log, as `(seq, network, kind, resource_id,
/// state, recorded_at)`.
///
/// Read with the engine because no trait method reads the history
/// yet. What these tests use it for is the one thing that cannot be
/// checked from the outside: that a write and the event describing it
/// are the same transaction, so a write that was refused leaves no
/// event behind.
fn events(connection: &Connection) -> Vec<(i64, String, String, String, Option<String>, i64)> {
    let mut statement = connection
        .prepare("SELECT seq, network, kind, resource_id, state, recorded_at FROM event_log ORDER BY seq")
        .unwrap();

    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .unwrap();

    rows.map(|row| row.unwrap()).collect()
}

#[tokio::test]
async fn two_networks_hold_the_same_addresses_and_each_gets_its_own_answer() {
    let fixture = TwoNetworks::new("two-networks").await;
    let view = fixture.store.read().await.unwrap();

    let alpha = view.address_ranges(ALPHA).await.unwrap();
    let beta = view.address_ranges(BETA).await.unwrap();

    // Identical spans, identical names, and two different ranges.
    assert_eq!(alpha.len(), 1);
    assert_eq!(beta.len(), 1);
    assert_eq!(alpha[0].first, beta[0].first);
    assert_eq!(alpha[0].last, beta[0].last);
    assert_eq!(alpha[0].name, beta[0].name);

    // Each row says which network it came from, which is what lets a
    // layer above check that the answer it got is the answer it asked
    // for.
    assert_eq!(alpha[0].network, ALPHA);
    assert_eq!(beta[0].network, BETA);

    // And they are distinct rows, written at different positions.
    assert_ne!(alpha[0].cursor, beta[0].cursor);
}

#[tokio::test]
async fn every_write_returns_a_position_later_than_the_last() {
    let fixture = TwoNetworks::new("positions").await;

    let first = fixture
        .store
        .create_network(&OPERATOR, "gamma")
        .await
        .unwrap();
    let second = fixture
        .store
        .create_address_range(&OPERATOR, "gamma", POOL, POOL_FIRST, POOL_LAST)
        .await
        .unwrap();

    assert_eq!(first.epoch(), &fixture.store.epoch());
    assert_eq!(second.epoch(), &fixture.store.epoch());
    assert!(
        second.sequence() > first.sequence(),
        "{second} should be after {first}"
    );
}

#[tokio::test]
async fn a_claim_on_an_interface_another_network_holds_is_refused_and_names_it() {
    let fixture = TwoNetworks::new("claim-conflict").await;

    // The second network tries to claim the interface the first has.
    let refusal = fixture
        .store
        .attach_interface(&OPERATOR, BETA, ALPHA_NAMESPACE, IFNAME)
        .await
        .unwrap_err();

    match &refusal {
        Error::Conflict { kind, id, held_by } => {
            assert_eq!(*kind, "attachment");
            assert_eq!(id, &format!("{ALPHA_NAMESPACE}/{IFNAME}"));
            assert!(held_by.contains(ALPHA), "{held_by}");
        }
        other => panic!("expected a refusal naming the holder, got {other:?}"),
    }

    // An operator reads the sentence rather than the variant, so the
    // sentence has to name both the interface and the network that
    // holds it.
    let message = refusal.to_string();
    assert!(message.contains(IFNAME), "{message}");
    assert!(message.contains(ALPHA), "{message}");
}

#[tokio::test]
async fn the_database_refuses_a_second_networks_claim_without_the_trait() {
    let fixture = TwoNetworks::new("claim-constraint").await;

    // Deliberately behind the interface. The refusal above is good
    // manners; this is the guarantee. An interface belonging to
    // exactly one network is the one validation where a cross-network
    // leak would be configured rather than coded, so it is a key in
    // the schema and not a check in a function -- and the only way to
    // show that is to write the conflicting row with no function in
    // the way.
    let connection = fixture.behind_the_store();
    let refused = connection.execute(
        "INSERT INTO attachment (namespace, ifname, network, cursor_seq)
         VALUES (?1, ?2, ?3, 1)",
        rusqlite::params![ALPHA_NAMESPACE, IFNAME, BETA],
    );

    match refused {
        Err(rusqlite::Error::SqliteFailure(failure, Some(message))) => {
            assert_eq!(failure.code, ErrorCode::ConstraintViolation);
            assert_eq!(
                message,
                "UNIQUE constraint failed: attachment.namespace, attachment.ifname"
            );
        }
        other => panic!("the database accepted a second claim on an interface: {other:?}"),
    }

    // And the first network still holds it.
    let owner = fixture
        .store
        .interface_owner(ALPHA_NAMESPACE, IFNAME)
        .await
        .unwrap()
        .expect("the interface is claimed");
    assert_eq!(owner.network, ALPHA);
}

#[tokio::test]
async fn a_view_answers_which_network_holds_an_interface_at_its_own_position() {
    let fixture = TwoNetworks::new("owner-through-a-view").await;

    // The same question the store answers without a view, asked of
    // one, because a caller that resolves an interface and then reads
    // the attachment has to be answered about one instant: two
    // independent reads of a changing store agree most of the time,
    // which is the property that produces an answer describing two
    // states that were never true together.
    let view = fixture.store.read().await.unwrap();

    let alpha = view
        .interface_owner(ALPHA_NAMESPACE, IFNAME)
        .await
        .unwrap()
        .expect("the first network's interface");
    let beta = view
        .interface_owner(BETA_NAMESPACE, IFNAME)
        .await
        .unwrap()
        .expect("the second network's interface");

    assert_eq!(alpha.network, ALPHA);
    assert_eq!(beta.network, BETA);

    // The attachment each resolution names, read through the same
    // view, agrees with it -- and with the position the view reads at,
    // which is what the whole arrangement is for.
    let claimed = view
        .attachment(&alpha.network, ALPHA_NAMESPACE, IFNAME)
        .await
        .unwrap()
        .expect("the attachment the resolution named");
    assert_eq!(claimed, alpha);
    assert_eq!(alpha.cursor.epoch(), view.cursor().epoch());

    // An interface no network has claimed is absent rather than
    // refused: nothing crossed between networks, and the two faults
    // have different fixes.
    assert!(
        view.interface_owner(ALPHA_NAMESPACE, "eth9")
            .await
            .unwrap()
            .is_none()
    );

    drop(view);
    assert_eq!(fixture.store.cross_network_answers(), 0);
}

#[tokio::test]
async fn the_same_interface_name_in_two_namespaces_belongs_to_two_networks() {
    let fixture = TwoNetworks::new("namespaces").await;

    // The fixture claimed `eth0` in both namespaces, for different
    // networks. Without the namespace in the identity the second
    // claim would have been the refusal above, and a consumer that
    // named its interfaces by role rather than by network would be
    // unable to configure two of them.
    let alpha = fixture
        .store
        .interface_owner(ALPHA_NAMESPACE, IFNAME)
        .await
        .unwrap()
        .expect("the first network's interface");
    let beta = fixture
        .store
        .interface_owner(BETA_NAMESPACE, IFNAME)
        .await
        .unwrap()
        .expect("the second network's interface");

    assert_eq!(alpha.network, ALPHA);
    assert_eq!(beta.network, BETA);
    assert_eq!(alpha.ifname, beta.ifname);
}

#[tokio::test]
async fn an_unclaimed_interface_has_no_owner() {
    let fixture = TwoNetworks::new("unclaimed").await;

    assert!(
        fixture
            .store
            .interface_owner(ALPHA_NAMESPACE, "eth9")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn one_networks_view_does_not_show_another_networks_interface() {
    let fixture = TwoNetworks::new("scoped-attachment").await;
    let view = fixture.store.read().await.unwrap();

    // The interface exists and is claimed, but not by this network,
    // so the answer scoped to this network is that there is nothing
    // here. The store-global question is the only one that can say
    // otherwise, and it says so by returning the network it found.
    assert!(
        view.attachment(ALPHA, BETA_NAMESPACE, IFNAME)
            .await
            .unwrap()
            .is_none()
    );

    let alphas = view.attachments(ALPHA).await.unwrap();
    assert_eq!(alphas.len(), 1);
    assert_eq!(alphas[0].namespace, ALPHA_NAMESPACE);
}

#[tokio::test]
async fn a_view_does_not_see_a_write_committed_after_it_opened() {
    let fixture = TwoNetworks::new("snapshot").await;

    let view = fixture.store.read().await.unwrap();
    let before = view.networks().await.unwrap();
    let position = view.cursor().clone();

    // A write commits while the view is held. This is the whole of
    // the second demand on this layer: a consumer takes a snapshot,
    // then resumes a stream at the snapshot's position, and the two
    // must not overlap or leave a gap. If the view could see this
    // write, the consumer would be delivered it twice.
    let written = fixture
        .store
        .create_network(&OPERATOR, "gamma")
        .await
        .unwrap();
    assert!(written.sequence() > position.sequence());

    let after = view.networks().await.unwrap();
    assert_eq!(before, after);
    assert!(view.network("gamma").await.unwrap().is_none());

    // The view's position has not moved either, which is what makes
    // it the position to resume from.
    assert_eq!(view.cursor(), &position);

    // A view opened now does see it, so the absence above is the
    // view's position and not a write that failed.
    let later = fixture.store.read().await.unwrap();
    assert!(later.network("gamma").await.unwrap().is_some());
    assert!(later.cursor().sequence() >= written.sequence());
}

#[tokio::test]
async fn a_view_answers_several_reads_at_one_position() {
    let fixture = TwoNetworks::new("consistent-reads").await;

    let view = fixture.store.read().await.unwrap();
    let networks_before = view.networks().await.unwrap();

    // Two writes in different networks, between two reads of the same
    // view. A collection of independent getters would answer the
    // first read from before them and the second from after, and
    // nothing in the result would say which.
    let range = fixture
        .store
        .create_address_range(&OPERATOR, ALPHA, "second", in_pool(200), in_pool(210))
        .await
        .unwrap();
    fixture
        .store
        .create_network(&OPERATOR, "gamma")
        .await
        .unwrap();

    assert_eq!(view.networks().await.unwrap(), networks_before);
    assert_eq!(view.address_ranges(ALPHA).await.unwrap().len(), 1);
    assert!(view.cursor().sequence() < range.sequence());
}

#[tokio::test]
async fn dropping_a_view_ends_the_thread_holding_it() {
    let fixture = TwoNetworks::new("view-lifetime").await;

    assert_eq!(fixture.store.live_views(), 0);

    let view = fixture.store.read().await.unwrap();
    assert_eq!(fixture.store.live_views(), 1);

    let second = fixture.store.read().await.unwrap();
    assert_eq!(fixture.store.live_views(), 2);

    drop(second);
    // Deterministic rather than eventually true: dropping a view
    // joins its thread, so by the time the drop has returned the
    // thread has gone. A store that left the thread running would
    // hold a read transaction open for the life of the process, and
    // the first anybody would know of it is a much later test waiting
    // on something unrelated.
    assert_eq!(fixture.store.live_views(), 1);

    drop(view);
    assert_eq!(fixture.store.live_views(), 0);
}

#[tokio::test]
async fn dropping_the_store_stops_its_writer_and_refuses_further_work() {
    let fixture = TwoNetworks::new("store-lifetime").await;
    let census = fixture.store.census_for_test();
    assert_eq!(census.writers(), 1);

    drop(fixture);

    // The store's drop joins the writer thread, so this is true as
    // soon as the drop has returned rather than soon afterwards.
    assert_eq!(census.writers(), 0);
    assert_eq!(census.views(), 0);
}

#[tokio::test]
async fn a_change_computed_from_a_stale_position_is_refused() {
    let fixture = TwoNetworks::new("compare-and-set").await;

    let view = fixture.store.read().await.unwrap();
    let original = view
        .address_range(ALPHA, POOL)
        .await
        .unwrap()
        .expect("the fixture's pool");
    drop(view);

    // One resize succeeds and moves the range's position.
    let moved = fixture
        .store
        .update_address_range(
            &OPERATOR,
            ALPHA,
            POOL,
            &original.cursor,
            in_pool(20),
            in_pool(90),
        )
        .await
        .unwrap();
    assert!(moved.sequence() > original.cursor.sequence());

    // A second resize computed from the position that was read before
    // the first one is refused, naming both positions. Expressed as a
    // read and then a write, this is the sequence that would have
    // silently moved a pool over addresses something else was told it
    // owned.
    let refusal = fixture
        .store
        .update_address_range(
            &OPERATOR,
            ALPHA,
            POOL,
            &original.cursor,
            in_pool(30),
            in_pool(40),
        )
        .await
        .unwrap_err();

    match &refusal {
        Error::Changed {
            kind,
            id,
            expected,
            found,
        } => {
            assert_eq!(*kind, "address range");
            assert_eq!(id, POOL);
            assert_eq!(expected, &original.cursor.to_string());
            assert_eq!(found, &moved.to_string());
        }
        other => panic!("expected a refusal naming both positions, got {other:?}"),
    }

    // The range is still where the successful resize left it.
    let view = fixture.store.read().await.unwrap();
    let current = view.address_range(ALPHA, POOL).await.unwrap().unwrap();
    assert_eq!(current.first, in_pool(20));
    assert_eq!(current.last, in_pool(90));
    assert_eq!(current.cursor, moved);
}

/// The lease time every network starts with, which is the schema's and
/// is written in the migration rather than here. Restated as a literal
/// so that a test reading it back is checking the database's answer
/// against the number a reader of this file expects, and not against
/// the database's answer to the same question.
const DEFAULT_LEASE_SECONDS: i64 = 43_200;

#[tokio::test]
async fn each_network_hands_out_its_own_lease_time_over_the_same_address() {
    let fixture = TwoNetworks::new("lease-time").await;

    // Neither network has been configured, so both answer with the
    // schema's default. A network with no lease time would be one no
    // client could be answered from at all, which is why the create
    // path leaves nothing for an operator to finish.
    let view = fixture.store.read().await.unwrap();
    let before = view.networks().await.unwrap();
    assert_eq!(
        before
            .iter()
            .map(|network| (network.name.as_str(), network.lease_seconds))
            .collect::<Vec<_>>(),
        vec![
            (ALPHA, DEFAULT_LEASE_SECONDS),
            (BETA, DEFAULT_LEASE_SECONDS)
        ]
    );
    let alpha = view.network(ALPHA).await.unwrap().expect("the network");
    let beta = view.network(BETA).await.unwrap().expect("the network");
    drop(view);

    let shortened = 7_200;
    let configured = fixture
        .store
        .update_network(&OPERATOR, ALPHA, &alpha.cursor, shortened, false)
        .await
        .expect("a lease time");

    // One network changed and the other did not, read at one position
    // so that the two answers describe one instant.
    let view = fixture.store.read().await.unwrap();
    let alpha = view.network(ALPHA).await.unwrap().expect("the network");
    let beta_after = view.network(BETA).await.unwrap().expect("the network");
    assert_eq!(alpha.lease_seconds, shortened);
    assert_eq!(alpha.cursor, configured);
    assert_eq!(beta_after.lease_seconds, DEFAULT_LEASE_SECONDS);
    assert_eq!(
        beta_after.cursor, beta.cursor,
        "the other network was rewritten by a write that did not name it"
    );
    drop(view);

    // The write left an event at the position it returned, carrying
    // the state a consumer would apply rather than the change that
    // produced it. Read with the engine, as every other test of the
    // log here does, because no trait method reads it.
    let connection = fixture.behind_the_store();
    let event: (String, String, i64) = connection
        .query_row(
            "SELECT network, kind, json_extract(state, '$.lease_seconds')
               FROM event_log WHERE seq = ?1",
            rusqlite::params![i64::try_from(configured.sequence()).unwrap()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(
        (event.0.as_str(), event.1.as_str(), event.2),
        (ALPHA, "network", shortened)
    );

    // And the value is per network where it is used: one address, held
    // in both networks by the same client, for the term its own
    // network configured. A lease time kept anywhere but on the
    // network would give these two leases one expiry, and a
    // single-network test could never see it.
    let shared = in_pool(30);
    let holder = presenting(SelectorKind::Mac, SHARED_MAC);
    let mut expiries = Vec::new();
    for network in [ALPHA, BETA] {
        let view = fixture.store.read().await.unwrap();
        let term = view
            .network(network)
            .await
            .unwrap()
            .expect("the network")
            .lease_seconds;
        drop(view);

        let (_, lease) = fixture
            .store
            .acquire_lease(&OPERATOR, network, &holder, shared, term, None)
            .await
            .expect("a lease in each network on the one address");
        expiries.push(lease.expires_at);
    }

    assert_eq!(
        expiries,
        vec![FIXTURE_NOW + shortened, FIXTURE_NOW + DEFAULT_LEASE_SECONDS]
    );
    assert_eq!(fixture.store.cross_network_answers(), 0);
}

#[tokio::test]
async fn a_name_a_network_already_has_is_refused_and_leaves_that_network_alone() {
    let fixture = TwoNetworks::new("network-name-in-use").await;

    let view = fixture.store.read().await.unwrap();
    let before = view.network(ALPHA).await.unwrap().expect("the network");
    drop(view);

    let refusal = fixture
        .store
        .create_network(&OPERATOR, ALPHA)
        .await
        .unwrap_err();

    match &refusal {
        Error::Conflict { kind, id, held_by } => {
            assert_eq!(*kind, "network");
            assert_eq!(id, ALPHA);
            assert!(held_by.contains("already exists"), "{held_by}");
        }
        other => panic!("expected a conflict naming the network, got {other:?}"),
    }

    // Worth asserting rather than assuming, because a create writes
    // the row before the event that describes it -- the row is where
    // the lease time the event has to carry comes from -- so the
    // collision is detected by a statement that has already begun
    // writing. What must not survive it is a changed network, here or
    // in the one that holds the same addresses and was never named.
    let view = fixture.store.read().await.unwrap();
    assert_eq!(
        view.network(ALPHA).await.unwrap().expect("the network"),
        before
    );
    assert_eq!(view.networks().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_lease_time_computed_from_a_stale_position_is_refused() {
    let fixture = TwoNetworks::new("lease-time-compare-and-set").await;

    let view = fixture.store.read().await.unwrap();
    let original = view.network(ALPHA).await.unwrap().expect("the network");
    drop(view);

    let configured = fixture
        .store
        .update_network(&OPERATOR, ALPHA, &original.cursor, 7_200, false)
        .await
        .unwrap();

    // The second write was computed from what the first caller read,
    // which is the sequence that would otherwise discard the first
    // change with nothing saying so -- and the clients that renewed in
    // between would be the ones holding the wrong number.
    let refusal = fixture
        .store
        .update_network(&OPERATOR, ALPHA, &original.cursor, 600, false)
        .await
        .unwrap_err();

    match &refusal {
        Error::Changed {
            kind,
            id,
            expected,
            found,
        } => {
            assert_eq!(*kind, "network");
            assert_eq!(id, ALPHA);
            assert_eq!(expected, &original.cursor.to_string());
            assert_eq!(found, &configured.to_string());
        }
        other => panic!("expected a refusal naming both positions, got {other:?}"),
    }

    // The refused write left nothing behind, in its own network or in
    // the one that holds the same addresses.
    let view = fixture.store.read().await.unwrap();
    let alpha = view.network(ALPHA).await.unwrap().expect("the network");
    let beta = view.network(BETA).await.unwrap().expect("the network");
    assert_eq!(alpha.lease_seconds, 7_200);
    assert_eq!(alpha.cursor, configured);
    assert_eq!(beta.lease_seconds, DEFAULT_LEASE_SECONDS);
}

#[tokio::test]
async fn a_lease_time_no_client_could_be_given_is_refused() {
    let fixture = TwoNetworks::new("lease-time-bounds").await;

    let view = fixture.store.read().await.unwrap();
    let alpha = view.network(ALPHA).await.unwrap().expect("the network");
    let beta = view.network(BETA).await.unwrap().expect("the network");
    drop(view);

    // Zero and below are not durations; one second is a duration from
    // which the renewal and rebinding times a client is also given
    // both come out as zero, which is an answer it cannot act on; and
    // above the thirty-two bits the duration reaches a client in is a
    // number an operator could set, read back, and never see take
    // effect.
    for value in [0, -1, 1, i64::from(u32::MAX) + 1] {
        let refusal = fixture
            .store
            .update_network(&OPERATOR, ALPHA, &alpha.cursor, value, false)
            .await
            .unwrap_err();

        match &refusal {
            Error::Invalid { what, detail } => {
                assert_eq!(*what, "lease time");
                assert!(detail.contains(&value.to_string()), "{detail}");
                // The sentence is what an operator reads, so it is
                // asserted as a sentence. `contains` alone passes over
                // a literal that was wrapped across source lines
                // without the backslash that joins them, which is a
                // run of spaces in the middle of the message and has
                // happened here.
                assert!(!detail.contains("  "), "a gap in the middle of {detail:?}");
                assert!(
                    detail.ends_with(|last: char| last.is_alphanumeric()),
                    "{detail}"
                );
            }
            other => panic!("expected a refusal naming the value, got {other:?}"),
        }
    }

    // Refused before anything was written, so neither network moved
    // and the log has nothing to tell a consumer about.
    let view = fixture.store.read().await.unwrap();
    assert_eq!(
        view.network(ALPHA).await.unwrap().expect("the network"),
        alpha
    );
    assert_eq!(
        view.network(BETA).await.unwrap().expect("the network"),
        beta
    );
}

#[tokio::test]
async fn an_overlap_is_refused_within_a_network_and_ignored_between_them() {
    let fixture = TwoNetworks::new("range-overlap").await;

    // A span neither network's pool covers, given to one of them.
    fixture
        .store
        .create_address_range(&OPERATOR, ALPHA, "high", in_pool(200), in_pool(210))
        .await
        .expect("a second range in a network that has room for it");

    // Overlapping it in the same network is refused, because "the
    // lowest free address in this network" would then have two
    // answers, and the refusal names the range in the way.
    let refusal = fixture
        .store
        .create_address_range(&OPERATOR, ALPHA, "higher", in_pool(205), in_pool(215))
        .await
        .unwrap_err();

    match &refusal {
        Error::Conflict { kind, held_by, .. } => {
            assert_eq!(*kind, "address range");
            assert!(held_by.contains("high"), "{held_by}");
        }
        other => panic!("expected an overlap to be refused, got {other:?}"),
    }

    // The same span in the other network overlaps nothing that
    // network owns, and is accepted. The two networks' addresses are
    // written the same way and are not the same addresses -- which is
    // why the overlap check names the network in its statement rather
    // than asking about the address space.
    fixture
        .store
        .create_address_range(&OPERATOR, BETA, "higher", in_pool(205), in_pool(215))
        .await
        .expect("the other network's addresses are its own");

    // The fixture itself is the other half of this: both networks
    // already own a range called the same thing over exactly the same
    // addresses, which is not a conflict and never was.
    let view = fixture.store.read().await.unwrap();
    let alpha = view.address_range(ALPHA, POOL).await.unwrap().unwrap();
    let beta = view.address_range(BETA, POOL).await.unwrap().unwrap();
    assert_eq!((alpha.first, alpha.last), (beta.first, beta.last));
}

#[tokio::test]
async fn a_range_that_runs_backwards_is_refused() {
    let fixture = TwoNetworks::new("backwards-range").await;

    let refusal = fixture
        .store
        .create_address_range(&OPERATOR, ALPHA, "backwards", in_pool(200), in_pool(190))
        .await
        .unwrap_err();

    assert!(matches!(refusal, Error::Invalid { .. }), "{refusal:?}");
}

#[tokio::test]
async fn a_range_cannot_be_given_to_a_network_that_does_not_exist() {
    let fixture = TwoNetworks::new("unknown-network").await;

    let refusal = fixture
        .store
        .create_address_range(&OPERATOR, "delta", POOL, POOL_FIRST, POOL_LAST)
        .await
        .unwrap_err();

    match &refusal {
        Error::UnknownNetwork { network } => assert_eq!(network, "delta"),
        other => panic!("expected the network to be named, got {other:?}"),
    }
}

#[tokio::test]
async fn a_network_with_anything_still_in_it_will_not_be_removed() {
    let fixture = TwoNetworks::new("delete-network").await;

    let view = fixture.store.read().await.unwrap();
    let network = view.network(ALPHA).await.unwrap().expect("the network");
    let range = view.address_range(ALPHA, POOL).await.unwrap().unwrap();
    let attachment = view
        .attachment(ALPHA, ALPHA_NAMESPACE, IFNAME)
        .await
        .unwrap()
        .unwrap();
    drop(view);

    let refusal = fixture
        .store
        .delete_network(&OPERATOR, ALPHA, &network.cursor)
        .await
        .unwrap_err();
    assert!(matches!(refusal, Error::Conflict { .. }), "{refusal:?}");

    // Emptied in the right order, it goes.
    fixture
        .store
        .detach_interface(
            &OPERATOR,
            ALPHA,
            ALPHA_NAMESPACE,
            IFNAME,
            &attachment.cursor,
        )
        .await
        .unwrap();
    fixture
        .store
        .delete_address_range(&OPERATOR, ALPHA, POOL, &range.cursor)
        .await
        .unwrap();
    fixture
        .store
        .delete_network(&OPERATOR, ALPHA, &network.cursor)
        .await
        .unwrap();

    // And the other network is untouched, which is the assertion a
    // single-network test could not make.
    let view = fixture.store.read().await.unwrap();
    assert!(view.network(ALPHA).await.unwrap().is_none());
    assert!(view.network(BETA).await.unwrap().is_some());
    assert_eq!(view.address_ranges(BETA).await.unwrap().len(), 1);
    assert_eq!(view.attachments(BETA).await.unwrap().len(), 1);
}

#[tokio::test]
async fn an_interface_another_network_holds_cannot_be_detached() {
    let fixture = TwoNetworks::new("detach-scope").await;

    let view = fixture.store.read().await.unwrap();
    let held = view
        .attachment(ALPHA, ALPHA_NAMESPACE, IFNAME)
        .await
        .unwrap()
        .unwrap();
    drop(view);

    // The second network presents the first network's interface, with
    // the correct position for it. Scoped to the network that asked,
    // there is nothing of that name to release.
    let refusal = fixture
        .store
        .detach_interface(&OPERATOR, BETA, ALPHA_NAMESPACE, IFNAME, &held.cursor)
        .await
        .unwrap_err();

    assert!(matches!(refusal, Error::NotFound { .. }), "{refusal:?}");
    assert_eq!(
        fixture
            .store
            .interface_owner(ALPHA_NAMESPACE, IFNAME)
            .await
            .unwrap()
            .unwrap()
            .network,
        ALPHA
    );
}

#[tokio::test]
async fn every_write_leaves_one_event_at_the_position_it_returned() {
    let fixture = TwoNetworks::new("events").await;

    let created = fixture
        .store
        .create_network(&OPERATOR, "gamma")
        .await
        .unwrap();
    let range = fixture
        .store
        .create_address_range(&OPERATOR, "gamma", "pool-two", in_pool(150), in_pool(160))
        .await
        .unwrap();

    let connection = fixture.behind_the_store();
    let log = events(&connection);

    let network_event = log
        .iter()
        .find(|event| event.0 == i64::try_from(created.sequence()).unwrap())
        .expect("the network's write left an event at its own position");
    assert_eq!(network_event.1, "gamma");
    assert_eq!(network_event.2, "network");
    assert_eq!(network_event.3, "gamma");
    assert_eq!(network_event.5, FIXTURE_NOW);

    let range_event = log
        .iter()
        .find(|event| event.0 == i64::try_from(range.sequence()).unwrap())
        .expect("the range's write left an event at its own position");
    assert_eq!(range_event.1, "gamma");
    assert_eq!(range_event.2, "address-range");
    assert_eq!(range_event.3, "pool-two");

    // The state is the resource's whole post-state, built by the
    // engine so that a name containing a quote is quoted rather than
    // producing a payload that parses as something else.
    let first: i64 = connection
        .query_row(
            "SELECT json_extract(state, '$.first') FROM event_log WHERE seq = ?1",
            rusqlite::params![range_event.0],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(first, i64::from(u32::from(in_pool(150))));

    // Every event names its network, including when it was written
    // through a method that already did.
    assert!(log.iter().all(|event| !event.1.is_empty()));
}

#[tokio::test]
async fn a_deletion_is_an_event_with_no_state() {
    let fixture = TwoNetworks::new("deletion-events").await;

    let view = fixture.store.read().await.unwrap();
    let range = view.address_range(BETA, POOL).await.unwrap().unwrap();
    drop(view);

    let removed = fixture
        .store
        .delete_address_range(&OPERATOR, BETA, POOL, &range.cursor)
        .await
        .unwrap();

    let connection = fixture.behind_the_store();
    let state: Option<String> = connection
        .query_row(
            "SELECT state FROM event_log WHERE seq = ?1",
            rusqlite::params![i64::try_from(removed.sequence()).unwrap()],
            |row| row.get(0),
        )
        .unwrap();

    // Absence rather than a kind of its own, so that applying an
    // event is one rule and applying it twice does no harm.
    assert!(state.is_none());
}

#[tokio::test]
async fn a_refused_write_leaves_no_event() {
    let fixture = TwoNetworks::new("refused-events").await;

    let connection = fixture.behind_the_store();
    let before = events(&connection).len();

    // The event is appended inside the write's own transaction, so a
    // write the database refuses takes its event down with it. The
    // alternative -- an event appended first, or afterwards -- gives
    // a history that either reports changes that never happened or
    // misses ones that did, and this suite would not notice either
    // without this assertion.
    fixture
        .store
        .attach_interface(&OPERATOR, BETA, ALPHA_NAMESPACE, IFNAME)
        .await
        .unwrap_err();
    fixture
        .store
        .create_address_range(&OPERATOR, ALPHA, "overlapping", in_pool(50), in_pool(60))
        .await
        .unwrap_err();
    fixture
        .store
        .create_network(&OPERATOR, ALPHA)
        .await
        .unwrap_err();

    assert_eq!(events(&connection).len(), before);
}

#[tokio::test]
async fn an_event_is_stamped_with_the_store_clock() {
    let fixture = TwoNetworks::new("clock").await;

    fixture.clock.advance(60);
    let created = fixture
        .store
        .create_network(&OPERATOR, "gamma")
        .await
        .unwrap();

    let connection = fixture.behind_the_store();
    let recorded: i64 = connection
        .query_row(
            "SELECT recorded_at FROM event_log WHERE seq = ?1",
            rusqlite::params![i64::try_from(created.sequence()).unwrap()],
            |row| row.get(0),
        )
        .unwrap();

    // The injected clock is the only clock: the column has no
    // default, so a second source of time would have to be written in
    // code rather than arriving silently from the engine.
    assert_eq!(recorded, FIXTURE_NOW + 60);
}

#[tokio::test]
async fn a_name_the_store_could_not_report_back_is_refused() {
    let fixture = TwoNetworks::new("names").await;

    assert!(matches!(
        fixture.store.create_network(&OPERATOR, "").await,
        Err(Error::Invalid { .. })
    ));
    assert!(matches!(
        fixture
            .store
            .attach_interface(&OPERATOR, ALPHA, "ns/with-a-separator", "eth1")
            .await,
        Err(Error::Invalid { .. })
    ));
}

#[tokio::test]
async fn the_epoch_and_the_schema_version_describe_the_whole_store() {
    let fixture = TwoNetworks::new("identity").await;

    assert_eq!(
        fixture.store.schema_version(),
        crate::schema::SCHEMA_VERSION
    );

    // Every cursor the store issues is in its epoch, which is what a
    // consumer compares before trying to resume.
    let written = fixture
        .store
        .create_network(&OPERATOR, "gamma")
        .await
        .unwrap();
    assert_eq!(written.epoch(), &fixture.store.epoch());

    let view = fixture.store.read().await.unwrap();
    assert_eq!(view.cursor().epoch(), &fixture.store.epoch());
}

#[tokio::test]
async fn two_networks_with_the_same_client_bound_differently_each_answer_their_own() {
    let fixture = TwoNetworks::new("same-mac").await;
    let mac = selector(SelectorKind::Mac, SHARED_MAC);

    // One hardware address, configured in both networks, at
    // different addresses. This is the project's central property
    // expressed as a lookup: the same client is two unrelated clients
    // in two networks, legitimately, and an answer out of the wrong
    // one is the failure the whole store is built to prevent.
    configure(&fixture, ALPHA, &mac, in_pool(11)).await;
    configure(&fixture, BETA, &mac, in_pool(22)).await;

    let identity = presenting(SelectorKind::Mac, SHARED_MAC);
    let view = fixture.store.read().await.unwrap();

    let alpha = view
        .lookup_binding(ALPHA, &identity)
        .await
        .unwrap()
        .expect("the first network's binding");
    let beta = view
        .lookup_binding(BETA, &identity)
        .await
        .unwrap()
        .expect("the second network's binding");

    assert_eq!(alpha.address, in_pool(11));
    assert_eq!(beta.address, in_pool(22));

    // Each answer says which network it came from, which is what lets
    // a layer above check that the answer it got is the answer it
    // asked for.
    assert_eq!(alpha.network, ALPHA);
    assert_eq!(beta.network, BETA);

    // Both matched the same selector and are nonetheless two
    // different bindings, written at two different positions.
    assert_eq!(alpha.selector, mac);
    assert_eq!(beta.selector, mac);
    assert_ne!(alpha.cursor, beta.cursor);

    drop(view);
    assert_eq!(fixture.store.cross_network_answers(), 0);
}

#[tokio::test]
async fn the_same_client_arriving_on_each_networks_interface_is_answered_from_that_network() {
    let fixture = TwoNetworks::new("same-mac-interfaces").await;
    let mac = selector(SelectorKind::Mac, SHARED_MAC);

    configure(&fixture, ALPHA, &mac, in_pool(11)).await;
    configure(&fixture, BETA, &mac, in_pool(22)).await;

    // The fixture gives both networks an interface called `eth0`, in
    // a namespace of its own. Starting from the interface rather than
    // from the network is what the datapath does, so this is the same
    // two-network question asked the way a packet asks it.
    let identity = presenting(SelectorKind::Mac, SHARED_MAC);
    let view = fixture.store.read().await.unwrap();

    let alpha = view
        .explain(ALPHA_NAMESPACE, IFNAME, &identity)
        .await
        .unwrap();
    let beta = view
        .explain(BETA_NAMESPACE, IFNAME, &identity)
        .await
        .unwrap();

    assert_eq!(alpha.network.as_deref(), Some(ALPHA));
    assert_eq!(beta.network.as_deref(), Some(BETA));
    assert_eq!(alpha.matched.expect("a match").address, in_pool(11));
    assert_eq!(beta.matched.expect("a match").address, in_pool(22));

    // And asked through the form that names the network as well as
    // the interface, the same pair of answers.
    assert_eq!(
        view.lookup_binding_on_interface(ALPHA, ALPHA_NAMESPACE, IFNAME, &identity)
            .await
            .unwrap()
            .expect("a match")
            .address,
        in_pool(11)
    );
    assert_eq!(
        view.lookup_binding_on_interface(BETA, BETA_NAMESPACE, IFNAME, &identity)
            .await
            .unwrap()
            .expect("a match")
            .address,
        in_pool(22)
    );

    drop(view);
    assert_eq!(fixture.store.cross_network_answers(), 0);
}

#[tokio::test]
async fn the_highest_precedence_selector_a_client_presents_is_the_one_that_matches() {
    let fixture = TwoNetworks::new("precedence").await;

    // One binding per kind, all of them for the same client, each at
    // its own address so that the answer says which rule was applied
    // rather than only that something matched.
    let mut configured = Vec::new();
    for (index, (kind, value)) in PRESENTED.into_iter().enumerate() {
        let address = in_pool(11 + u8::try_from(index).unwrap());
        configured.push(configure(&fixture, ALPHA, &selector(kind, value), address).await);
    }

    let identity = presenting_everything();

    // Walk the published order from the top. The highest-precedence
    // binding still configured is the one that matches; removing it
    // brings the next into play, so one test walks the whole order
    // instead of asserting only its first element. A reordering of
    // the precedence fails here on the first kind it moved.
    for (expected, (kind, _)) in configured.iter().zip(PRESENTED) {
        let view = fixture.store.read().await.unwrap();
        let matched = view
            .lookup_binding(ALPHA, &identity)
            .await
            .unwrap()
            .expect("a client presenting five bound attributes matches one of them");

        assert_eq!(
            matched.selector.kind(),
            kind,
            "expected {kind} to win, and {} did",
            matched.selector.kind()
        );
        assert_eq!(&matched, expected);
        drop(view);

        fixture
            .store
            .delete_binding(&OPERATOR, ALPHA, &expected.selector, &expected.cursor)
            .await
            .unwrap();
    }

    // With none of them left the client matches nothing, which is a
    // complete answer and not a failure: a network may legitimately
    // have configured nothing for a client.
    let view = fixture.store.read().await.unwrap();
    assert!(
        view.lookup_binding(ALPHA, &identity)
            .await
            .unwrap()
            .is_none()
    );

    drop(view);
    assert_eq!(fixture.store.cross_network_answers(), 0);
}

#[tokio::test]
async fn a_binding_on_a_class_does_not_beat_one_on_the_client_itself() {
    let fixture = TwoNetworks::new("class-precedence").await;

    // The case the specification names: an operator who configured a
    // reservation against a hardware address and is told that a
    // vendor class matched has found a precedence problem, and would
    // rather find it here than in a guest.
    let mac = selector(SelectorKind::Mac, SHARED_MAC);
    let vendor = selector(SelectorKind::VendorClass, "udhcp 1.0");
    configure(&fixture, ALPHA, &mac, in_pool(11)).await;
    configure(&fixture, ALPHA, &vendor, in_pool(12)).await;

    let identity = presenting(SelectorKind::Mac, SHARED_MAC)
        .with(SelectorKind::VendorClass, "udhcp 1.0")
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    let matched = view
        .lookup_binding(ALPHA, &identity)
        .await
        .unwrap()
        .expect("a match");

    assert_eq!(matched.selector, mac);
    assert_eq!(matched.address, in_pool(11));

    // And a client of the same model that is not the reserved one
    // falls to the class binding, which is what the broad bindings
    // are for.
    let other = presenting(SelectorKind::Mac, "52:54:00:ff:ff:ff")
        .with(SelectorKind::VendorClass, "udhcp 1.0")
        .unwrap();
    let matched = view
        .lookup_binding(ALPHA, &other)
        .await
        .unwrap()
        .expect("a match");
    assert_eq!(matched.selector, vendor);
}

#[tokio::test]
async fn an_identity_the_client_asserts_beats_the_hardware_it_happens_to_be_in() {
    let fixture = TwoNetworks::new("client-id-precedence").await;

    // The half of the order most likely to be argued with, so it has
    // a test of its own. A client identifier is set deliberately and
    // exists precisely so that a replaced network card keeps its
    // address; a hardware address is a property of a card, changes
    // with it, and is duplicated the moment a template is cloned.
    let client_id = selector(SelectorKind::ClientId, "01:de:ad:be:ef");
    let mac = selector(SelectorKind::Mac, SHARED_MAC);
    configure(&fixture, ALPHA, &client_id, in_pool(11)).await;
    configure(&fixture, ALPHA, &mac, in_pool(12)).await;

    let identity = presenting(SelectorKind::ClientId, "01:de:ad:be:ef")
        .with(SelectorKind::Mac, SHARED_MAC)
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    let matched = view
        .lookup_binding(ALPHA, &identity)
        .await
        .unwrap()
        .expect("a match");

    assert_eq!(matched.selector, client_id);
    assert_eq!(matched.address, in_pool(11));
}

#[tokio::test]
async fn an_explanation_names_the_network_the_match_and_what_it_would_have_tried() {
    let fixture = TwoNetworks::new("explain").await;
    let mac = selector(SelectorKind::Mac, SHARED_MAC);
    configure(&fixture, ALPHA, &mac, in_pool(11)).await;

    let identity = presenting_everything();
    let view = fixture.store.read().await.unwrap();
    let explanation = view
        .explain(ALPHA_NAMESPACE, IFNAME, &identity)
        .await
        .unwrap();

    assert_eq!(explanation.namespace, ALPHA_NAMESPACE);
    assert_eq!(explanation.ifname, IFNAME);
    assert_eq!(explanation.network.as_deref(), Some(ALPHA));

    let matched = explanation.matched.expect("the hardware address matched");
    assert_eq!(matched.selector, mac);
    assert_eq!(matched.address, in_pool(11));

    // The selectors it would have consulted, in the order it would
    // have consulted them, whether or not each had a binding. This is
    // what turns "the hardware address matched" into "these two
    // outranked it and neither was configured", which is the only
    // complete check of an order this project invented.
    assert_eq!(explanation.considered, identity.selectors());
    assert_eq!(explanation.considered.len(), PRESENTED.len());
    assert_eq!(
        explanation.considered[0].kind(),
        SelectorKind::ClientId,
        "the explanation should report the order it would try, highest first"
    );

    // An explanation is an answer like any other and carries the
    // position it was computed at, so a consumer that is also
    // watching can order it against its stream.
    assert_eq!(&explanation.cursor, view.cursor());
}

#[tokio::test]
async fn an_explanation_for_an_interface_no_network_has_claimed_says_so() {
    let fixture = TwoNetworks::new("explain-unclaimed").await;

    // The fault that looks exactly like a binding that does not
    // match, and the reason the explanation reports the network it
    // resolved rather than only the match.
    let identity = presenting(SelectorKind::Mac, SHARED_MAC);
    let view = fixture.store.read().await.unwrap();
    let explanation = view
        .explain(ALPHA_NAMESPACE, "eth9", &identity)
        .await
        .unwrap();

    assert!(explanation.network.is_none());
    assert!(explanation.matched.is_none());

    // What the client presented is still reported: the attributes are
    // what they are whether or not there was a network to try them
    // in.
    assert_eq!(explanation.considered.len(), 1);
}

#[tokio::test]
async fn an_explanation_and_a_lookup_answer_from_one_code_path() {
    let fixture = TwoNetworks::new("explain-agrees").await;
    let mac = selector(SelectorKind::Mac, SHARED_MAC);
    let vendor = selector(SelectorKind::VendorClass, "udhcp 1.0");

    configure(&fixture, ALPHA, &mac, in_pool(11)).await;
    configure(&fixture, BETA, &vendor, in_pool(22)).await;

    // A diagnostic that reimplemented the matching could agree with
    // the documentation while the datapath did something else, which
    // would make it worse than having none. So: the same client, in
    // both networks, asked both ways.
    let identity = presenting_everything();
    let view = fixture.store.read().await.unwrap();

    for (network, namespace) in [(ALPHA, ALPHA_NAMESPACE), (BETA, BETA_NAMESPACE)] {
        let direct = view.lookup_binding(network, &identity).await.unwrap();
        let explained = view.explain(namespace, IFNAME, &identity).await.unwrap();

        assert_eq!(explained.network.as_deref(), Some(network));
        assert_eq!(explained.matched, direct, "in the network {network}");
    }
}

#[tokio::test]
async fn a_lookup_on_an_interface_another_network_holds_is_refused_and_counted() {
    let fixture = TwoNetworks::new("asserted-network").await;
    let mac = selector(SelectorKind::Mac, SHARED_MAC);
    configure(&fixture, ALPHA, &mac, in_pool(11)).await;
    configure(&fixture, BETA, &mac, in_pool(22)).await;
    assert_eq!(fixture.store.cross_network_answers(), 0);

    // The caller asserts that an interface belongs to its network and
    // it belongs to the other one. Answering from the asserted
    // network would serve one network's configuration to a client on
    // another's wire, and answering from the resolved one would serve
    // the caller an answer about a network it did not ask about, so
    // the only safe thing is to refuse.
    let identity = presenting(SelectorKind::Mac, SHARED_MAC);
    let view = fixture.store.read().await.unwrap();
    let refusal = view
        .lookup_binding_on_interface(ALPHA, BETA_NAMESPACE, IFNAME, &identity)
        .await
        .unwrap_err();

    match &refusal {
        Error::CrossNetwork {
            kind,
            id,
            asked,
            found,
        } => {
            assert_eq!(*kind, "attachment");
            assert_eq!(id, &format!("{BETA_NAMESPACE}/{IFNAME}"));
            assert_eq!(asked, ALPHA);
            assert_eq!(found, BETA);
        }
        other => panic!("expected a refusal naming both networks, got {other:?}"),
    }

    drop(view);
    assert_eq!(fixture.store.cross_network_answers(), 1);
}

#[tokio::test]
async fn an_interface_moved_behind_the_store_refuses_the_lookup_and_counts_it() {
    let fixture = TwoNetworks::new("cross-network-guard").await;
    let mac = selector(SelectorKind::Mac, SHARED_MAC);
    configure(&fixture, ALPHA, &mac, in_pool(11)).await;
    configure(&fixture, BETA, &mac, in_pool(22)).await;
    assert_eq!(fixture.store.cross_network_answers(), 0);

    // Deliberately behind the interface, because this is a state the
    // trait cannot produce. Through the trait an interface moves
    // networks by a detach and then an attach, each of which leaves
    // an event; here the row moves with nothing in the history saying
    // that it did -- a database that disagrees with its own history,
    // which is what a restore from the wrong backup, or a defect in a
    // later write path, would leave behind.
    let connection = fixture.behind_the_store();
    connection
        .execute(
            "UPDATE attachment SET network = ?1 WHERE namespace = ?2 AND ifname = ?3",
            rusqlite::params![BETA, ALPHA_NAMESPACE, IFNAME],
        )
        .unwrap();

    let identity = presenting(SelectorKind::Mac, SHARED_MAC);
    let view = fixture.store.read().await.unwrap();
    let refusal = view
        .lookup_binding_on_interface(ALPHA, ALPHA_NAMESPACE, IFNAME, &identity)
        .await
        .unwrap_err();

    match &refusal {
        Error::CrossNetwork {
            kind,
            id,
            asked,
            found,
        } => {
            assert_eq!(*kind, "attachment");
            assert_eq!(id, &format!("{ALPHA_NAMESPACE}/{IFNAME}"));
            assert_eq!(asked, ALPHA);
            assert_eq!(found, BETA);
        }
        other => panic!("expected a refusal naming both networks, got {other:?}"),
    }

    // An operator reads the sentence rather than the variant, and the
    // pair of networks is the whole of what makes it actionable.
    let message = refusal.to_string();
    assert!(message.contains(ALPHA), "{message}");
    assert!(message.contains(BETA), "{message}");

    // Refused rather than served, and counted. A mechanism that
    // noticed this and answered anyway would have turned the one
    // failure this project exists to prevent into a metric.
    drop(view);
    assert_eq!(fixture.store.cross_network_answers(), 1);
}

#[tokio::test]
async fn an_interface_no_network_holds_is_not_found_rather_than_counted() {
    let fixture = TwoNetworks::new("asserted-unclaimed").await;

    let identity = presenting(SelectorKind::Mac, SHARED_MAC);
    let view = fixture.store.read().await.unwrap();
    let refusal = view
        .lookup_binding_on_interface(ALPHA, ALPHA_NAMESPACE, "eth9", &identity)
        .await
        .unwrap_err();

    // Nothing crossed between networks, so this is a different fault
    // with a different fix, and the counter that should always be
    // zero stays zero.
    assert!(matches!(refusal, Error::NotFound { .. }), "{refusal:?}");
    drop(view);
    assert_eq!(fixture.store.cross_network_answers(), 0);
}

#[tokio::test]
async fn the_ordinary_work_of_the_store_never_counts_a_cross_network_answer() {
    let fixture = TwoNetworks::new("counter-zero").await;
    let mac = selector(SelectorKind::Mac, SHARED_MAC);
    let identity = presenting_everything();

    // Every surface this step added, over both networks, plus the
    // reads the steps before it added. The assertion at the end is
    // the one that matters: the counter is an alarm with no baseline
    // to interpret, which is only true if correct work never moves
    // it.
    for network in [ALPHA, BETA] {
        let binding = configure(&fixture, network, &mac, in_pool(11)).await;

        let view = fixture.store.read().await.unwrap();
        assert!(view.network(network).await.unwrap().is_some());
        assert_eq!(view.networks().await.unwrap().len(), 2);
        assert_eq!(view.attachments(network).await.unwrap().len(), 1);
        assert_eq!(view.address_ranges(network).await.unwrap().len(), 1);
        assert!(view.address_range(network, POOL).await.unwrap().is_some());
        assert_eq!(view.bindings(network).await.unwrap().len(), 1);
        assert!(view.binding(network, &mac).await.unwrap().is_some());
        assert!(
            view.lookup_binding(network, &identity)
                .await
                .unwrap()
                .is_some()
        );
        drop(view);

        let changed = fixture
            .store
            .update_binding(
                &OPERATOR,
                network,
                &mac,
                &binding.cursor,
                in_pool(12),
                Some("till-one"),
            )
            .await
            .unwrap();
        fixture
            .store
            .delete_binding(&OPERATOR, network, &mac, &changed)
            .await
            .unwrap();

        // The lease surfaces, over both networks, including the
        // address selection that reads several tables to choose one
        // address.
        let (_, leased) = fixture
            .store
            .allocate_lease(&OPERATOR, network, &identity, None, 86_400, None)
            .await
            .unwrap();
        fixture
            .store
            .renew_lease(&OPERATOR, network, leased.address, &identity, 86_400, None)
            .await
            .unwrap();

        let view = fixture.store.read().await.unwrap();
        assert_eq!(view.leases(network).await.unwrap().len(), 1);
        assert!(view.lease(network, leased.address).await.unwrap().is_some());
        assert_eq!(
            view.leases_held_by(network, &identity).await.unwrap().len(),
            1
        );
        let held = view
            .lease(network, leased.address)
            .await
            .unwrap()
            .expect("the lease");
        drop(view);

        fixture
            .store
            .revoke_lease(&OPERATOR, network, leased.address, &held.cursor)
            .await
            .unwrap();
        fixture
            .store
            .sweep_expired_leases(&OPERATOR, network)
            .await
            .unwrap();
    }

    let view = fixture.store.read().await.unwrap();
    for (network, namespace) in [(ALPHA, ALPHA_NAMESPACE), (BETA, BETA_NAMESPACE)] {
        view.explain(namespace, IFNAME, &identity).await.unwrap();
        view.attachment(network, namespace, IFNAME).await.unwrap();
        assert!(
            view.lookup_binding_on_interface(network, namespace, IFNAME, &identity)
                .await
                .unwrap()
                .is_none()
        );
    }
    drop(view);

    assert_eq!(fixture.store.cross_network_answers(), 0);
}

#[tokio::test]
async fn a_second_binding_for_one_selector_is_refused_and_the_other_network_is_unaffected() {
    let fixture = TwoNetworks::new("binding-conflict").await;
    let mac = selector(SelectorKind::Mac, SHARED_MAC);
    configure(&fixture, ALPHA, &mac, in_pool(11)).await;

    // Two configured answers for one client in one network is a
    // question with two answers, so the operator has to say which
    // they meant.
    let refusal = fixture
        .store
        .create_binding(&OPERATOR, ALPHA, &mac, in_pool(12), None)
        .await
        .unwrap_err();

    match &refusal {
        Error::Conflict { kind, id, held_by } => {
            assert_eq!(*kind, "binding");
            assert_eq!(id, &format!("mac:{SHARED_MAC}"));
            assert!(held_by.contains(ALPHA), "{held_by}");
        }
        other => panic!("expected a refusal naming the network, got {other:?}"),
    }

    // The same selector in the other network is not a conflict and
    // never was.
    fixture
        .store
        .create_binding(&OPERATOR, BETA, &mac, in_pool(12), None)
        .await
        .expect("the other network's clients are its own");

    let view = fixture.store.read().await.unwrap();
    assert_eq!(view.bindings(ALPHA).await.unwrap().len(), 1);
    assert_eq!(view.bindings(BETA).await.unwrap().len(), 1);
}

#[tokio::test]
async fn a_binding_changed_from_a_stale_position_is_refused() {
    let fixture = TwoNetworks::new("binding-compare-and-set").await;
    let mac = selector(SelectorKind::Mac, SHARED_MAC);
    let original = configure(&fixture, ALPHA, &mac, in_pool(11)).await;

    let moved = fixture
        .store
        .update_binding(
            &OPERATOR,
            ALPHA,
            &mac,
            &original.cursor,
            in_pool(12),
            Some("till-one"),
        )
        .await
        .unwrap();

    // A second change computed from the position read before the
    // first one is refused, naming both positions. As a read followed
    // by a write, this is the sequence that silently moves a client
    // off an address somebody else has been told about.
    let refusal = fixture
        .store
        .update_binding(&OPERATOR, ALPHA, &mac, &original.cursor, in_pool(13), None)
        .await
        .unwrap_err();
    assert!(matches!(refusal, Error::Changed { .. }), "{refusal:?}");

    let view = fixture.store.read().await.unwrap();
    let current = view.binding(ALPHA, &mac).await.unwrap().unwrap();
    assert_eq!(current.address, in_pool(12));
    assert_eq!(current.hostname.as_deref(), Some("till-one"));
    assert_eq!(current.cursor, moved);
}

#[tokio::test]
async fn a_network_with_a_binding_still_in_it_will_not_be_removed() {
    let fixture = TwoNetworks::new("binding-restrict").await;
    let mac = selector(SelectorKind::Mac, SHARED_MAC);
    let binding = configure(&fixture, ALPHA, &mac, in_pool(11)).await;

    let view = fixture.store.read().await.unwrap();
    let network = view.network(ALPHA).await.unwrap().unwrap();
    let range = view.address_range(ALPHA, POOL).await.unwrap().unwrap();
    let attachment = view
        .attachment(ALPHA, ALPHA_NAMESPACE, IFNAME)
        .await
        .unwrap()
        .unwrap();
    drop(view);

    fixture
        .store
        .detach_interface(
            &OPERATOR,
            ALPHA,
            ALPHA_NAMESPACE,
            IFNAME,
            &attachment.cursor,
        )
        .await
        .unwrap();
    fixture
        .store
        .delete_address_range(&OPERATOR, ALPHA, POOL, &range.cursor)
        .await
        .unwrap();

    // Emptied of everything but its bindings, the network still
    // refuses to go: deleting it and discarding what an operator
    // configured is not a thing to do quietly.
    let refusal = fixture
        .store
        .delete_network(&OPERATOR, ALPHA, &network.cursor)
        .await
        .unwrap_err();
    match &refusal {
        Error::Conflict { held_by, .. } => assert!(held_by.contains("binding"), "{held_by}"),
        other => panic!("expected the bindings to be named, got {other:?}"),
    }

    fixture
        .store
        .delete_binding(&OPERATOR, ALPHA, &mac, &binding.cursor)
        .await
        .unwrap();
    fixture
        .store
        .delete_network(&OPERATOR, ALPHA, &network.cursor)
        .await
        .unwrap();

    // And the other network is untouched, bindings included.
    let view = fixture.store.read().await.unwrap();
    assert!(view.network(ALPHA).await.unwrap().is_none());
    assert!(view.network(BETA).await.unwrap().is_some());
}

#[tokio::test]
async fn configuring_a_binding_leaves_one_event_carrying_its_selector() {
    let fixture = TwoNetworks::new("binding-events").await;
    let mac = selector(SelectorKind::Mac, SHARED_MAC);

    let written = fixture
        .store
        .create_binding(&OPERATOR, ALPHA, &mac, in_pool(11), Some("till-one"))
        .await
        .unwrap();

    let connection = fixture.behind_the_store();
    let log = events(&connection);
    let event = log
        .iter()
        .find(|event| event.0 == i64::try_from(written.sequence()).unwrap())
        .expect("the binding's write left an event at its own position");

    assert_eq!(event.1, ALPHA);
    assert_eq!(event.2, "binding");

    // The resource's identity within its network is its selector, and
    // the kind side of it cannot contain a colon, so the first colon
    // in this string is always the separator -- however many the
    // value has.
    assert_eq!(event.3, format!("mac:{SHARED_MAC}"));
    assert_eq!(event.5, FIXTURE_NOW);

    let (kind, address, hostname): (String, i64, String) = connection
        .query_row(
            "SELECT json_extract(state, '$.selector_kind'),
                    json_extract(state, '$.address'),
                    json_extract(state, '$.hostname')
             FROM event_log WHERE seq = ?1",
            rusqlite::params![event.0],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(kind, "mac");
    assert_eq!(address, i64::from(u32::from(in_pool(11))));
    assert_eq!(hostname, "till-one");

    // And a removal is the same identity with no state at all.
    let view = fixture.store.read().await.unwrap();
    let binding = view.binding(ALPHA, &mac).await.unwrap().unwrap();
    drop(view);
    let removed = fixture
        .store
        .delete_binding(&OPERATOR, ALPHA, &mac, &binding.cursor)
        .await
        .unwrap();

    let state: Option<String> = connection
        .query_row(
            "SELECT state FROM event_log WHERE seq = ?1",
            rusqlite::params![i64::try_from(removed.sequence()).unwrap()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(state.is_none());
}

#[tokio::test]
async fn the_database_refuses_a_selector_kind_no_lookup_would_consult() {
    let fixture = TwoNetworks::new("selector-kinds").await;
    let connection = fixture.behind_the_store();

    // Deliberately behind the interface, because what is being
    // checked is the constraint rather than the code above it. A
    // misspelled kind would otherwise be a binding an operator
    // configured, that the store stored, and that no lookup would
    // ever consult -- a configured answer silently never given.
    for kind in SelectorKind::ALL {
        connection
            .execute(
                "INSERT INTO binding
                     (network, selector_kind, selector_value, address, hostname, cursor_seq)
                 VALUES (?1, ?2, 'whatever', 1, NULL, 1)",
                rusqlite::params![ALPHA, kind.as_str()],
            )
            .unwrap_or_else(|error| panic!("the table refused the kind {kind}: {error}"));
    }

    let refused = connection.execute(
        "INSERT INTO binding
             (network, selector_kind, selector_value, address, hostname, cursor_seq)
         VALUES (?1, 'hostname', 'whatever', 1, NULL, 1)",
        rusqlite::params![ALPHA],
    );

    match refused {
        Err(rusqlite::Error::SqliteFailure(failure, _)) => {
            assert_eq!(failure.code, ErrorCode::ConstraintViolation);
        }
        other => panic!("the database accepted a kind no lookup knows: {other:?}"),
    }
}

#[tokio::test]
async fn a_hardware_address_matches_whichever_way_round_it_was_written() {
    let fixture = TwoNetworks::new("mac-form").await;

    // The operator copies the address off a label in upper case; the
    // client presents it in lower, with the other separator. A store
    // comparing the text as given would have a reservation that is
    // configured, visible in every listing, and never matched.
    let configured = selector(SelectorKind::Mac, "52-54-00-AA-BB-CC");
    configure(&fixture, ALPHA, &configured, in_pool(11)).await;

    let identity = presenting(SelectorKind::Mac, "52:54:00:aa:bb:cc");
    let view = fixture.store.read().await.unwrap();
    let matched = view
        .lookup_binding(ALPHA, &identity)
        .await
        .unwrap()
        .expect("a match whichever form each side used");

    assert_eq!(matched.address, in_pool(11));
    assert_eq!(matched.selector.value(), SHARED_MAC);
}

#[tokio::test]
async fn a_client_presenting_nothing_matches_nothing() {
    let fixture = TwoNetworks::new("no-attributes").await;
    configure(
        &fixture,
        ALPHA,
        &selector(SelectorKind::Mac, SHARED_MAC),
        in_pool(11),
    )
    .await;

    // A real question rather than a degenerate one: this is how a
    // caller asks what an entirely unknown client would be answered,
    // and the answer is nothing rather than whatever happens to be
    // configured first.
    let view = fixture.store.read().await.unwrap();
    assert!(
        view.lookup_binding(ALPHA, &ClientIdentity::new())
            .await
            .unwrap()
            .is_none()
    );

    let explanation = view
        .explain(ALPHA_NAMESPACE, IFNAME, &ClientIdentity::new())
        .await
        .unwrap();
    assert_eq!(explanation.network.as_deref(), Some(ALPHA));
    assert!(explanation.matched.is_none());
    assert!(explanation.considered.is_empty());
}

// ---------------------------------------------------------------------
// Leases.
// ---------------------------------------------------------------------

/// A lease long enough that advancing the clock by less than it
/// plainly leaves the lease inside its term.
const DAY: i64 = 86_400;

/// Four clients that are not each other.
const MAC_ONE: &str = "52:54:00:00:00:01";
/// The second.
const MAC_TWO: &str = "52:54:00:00:00:02";
/// The third.
const MAC_THREE: &str = "52:54:00:00:00:03";
/// The fourth.
const MAC_FOUR: &str = "52:54:00:00:00:04";

/// A client identified by its hardware address alone, which is the
/// ordinary case and the one an operator writes reservations against.
fn client(mac: &str) -> ClientIdentity {
    presenting(SelectorKind::Mac, mac)
}

/// Resize both networks' pools, so that a test can enumerate what an
/// allocation has to choose from.
///
/// Both of them, always. A test that shrank one network's pool and
/// left the other alone would be a test whose two-network assertion
/// had quietly become a comparison of two different configurations.
async fn repool(fixture: &TwoNetworks, first: Ipv4Addr, last: Ipv4Addr) {
    for network in [ALPHA, BETA] {
        let view = fixture.store.read().await.unwrap();
        let range = view
            .address_range(network, POOL)
            .await
            .unwrap()
            .expect("the pool");
        drop(view);

        fixture
            .store
            .update_address_range(&OPERATOR, network, POOL, &range.cursor, first, last)
            .await
            .expect("a resized pool");
    }
}

/// Take a lease on a named address and return it.
async fn take(
    fixture: &TwoNetworks,
    network: &str,
    identity: &ClientIdentity,
    address: Ipv4Addr,
    duration: i64,
) -> Lease {
    let (at, lease) = fixture
        .store
        .acquire_lease(&OPERATOR, network, identity, address, duration, None)
        .await
        .expect("a lease");

    // The position the write was assigned and the position the lease
    // records are the same thing, which every caller of this helper
    // is then free to stop checking.
    assert_eq!(lease.cursor, at);

    lease
}

/// Allocate an address and return the lease.
async fn allocate(
    fixture: &TwoNetworks,
    network: &str,
    identity: &ClientIdentity,
    requested: Option<Ipv4Addr>,
) -> Lease {
    let (at, lease) = fixture
        .store
        .allocate_lease(&OPERATOR, network, identity, requested, DAY, None)
        .await
        .expect("an allocated address");

    assert_eq!(lease.cursor, at);

    lease
}

/// The lease the store holds for an address now, if it holds one.
async fn read_lease(fixture: &TwoNetworks, network: &str, address: Ipv4Addr) -> Option<Lease> {
    let view = fixture.store.read().await.unwrap();

    view.lease(network, address).await.unwrap()
}

/// Every lease event in the log, as `(seq, network, resource_id,
/// state)`.
fn lease_events(connection: &Connection) -> Vec<(i64, String, String, Option<String>)> {
    events(connection)
        .into_iter()
        .filter(|(_, _, kind, _, _, _)| kind == "lease")
        .map(|(seq, network, _, id, state, _)| (seq, network, id, state))
        .collect()
}

#[tokio::test]
async fn two_networks_lease_the_same_address_to_different_clients_at_once() {
    let fixture = TwoNetworks::new("lease-two-networks").await;
    let one = client(MAC_ONE);
    let two = client(MAC_TWO);

    // One address, two networks, two unrelated clients. This is the
    // project's central property expressed as a lease: a lease is
    // keyed by the network and the address together, so the same
    // address in two networks is two leases and never one.
    let alpha = take(&fixture, ALPHA, &one, in_pool(50), DAY).await;
    let beta = take(&fixture, BETA, &two, in_pool(50), DAY).await;

    assert_eq!(alpha.address, beta.address);
    assert_eq!(alpha.network, ALPHA);
    assert_eq!(beta.network, BETA);
    assert_ne!(alpha.lease_id, beta.lease_id);

    let view = fixture.store.read().await.unwrap();
    assert_eq!(
        view.lease(ALPHA, in_pool(50))
            .await
            .unwrap()
            .expect("the first network's lease")
            .holder,
        selector(SelectorKind::Mac, MAC_ONE)
    );
    assert_eq!(
        view.lease(BETA, in_pool(50))
            .await
            .unwrap()
            .expect("the second network's lease")
            .holder,
        selector(SelectorKind::Mac, MAC_TWO)
    );

    // And the query that answers the question by client is scoped the
    // same way: the first network's client holds nothing in the
    // second, even though the address it holds exists in both.
    assert_eq!(view.leases_held_by(ALPHA, &one).await.unwrap().len(), 1);
    assert!(view.leases_held_by(BETA, &one).await.unwrap().is_empty());
    drop(view);

    // Revoking one leaves the other where it was, which is the
    // assertion a single-network test cannot make.
    fixture
        .store
        .revoke_lease(&OPERATOR, ALPHA, in_pool(50), &alpha.cursor)
        .await
        .unwrap();

    assert!(read_lease(&fixture, ALPHA, in_pool(50)).await.is_none());
    assert_eq!(
        read_lease(&fixture, BETA, in_pool(50))
            .await
            .expect("the second network's lease")
            .lease_id,
        beta.lease_id
    );

    assert_eq!(fixture.store.cross_network_answers(), 0);
}

#[tokio::test]
async fn the_pool_offers_the_lowest_free_address_and_each_network_has_its_own() {
    let fixture = TwoNetworks::new("lease-lowest-free").await;
    repool(&fixture, in_pool(10), in_pool(12)).await;

    // The tie-break within a pool is this project's own: nothing
    // specifies which address a server offers, and the lowest free
    // one is chosen because it is deterministic and reproducible in a
    // test where a counter or a hash of the client's identity would
    // be neither.
    for network in [ALPHA, BETA] {
        for (mac, expected) in [
            (MAC_ONE, in_pool(10)),
            (MAC_TWO, in_pool(11)),
            (MAC_THREE, in_pool(12)),
        ] {
            let lease = allocate(&fixture, network, &client(mac), None).await;
            assert_eq!(lease.address, expected, "in the network {network}");
            assert_eq!(lease.network, network);
        }

        // Three addresses, three clients, and the fourth is told why
        // rather than being given somebody else's.
        let refusal = fixture
            .store
            .allocate_lease(&OPERATOR, network, &client(MAC_FOUR), None, DAY, None)
            .await
            .unwrap_err();

        match &refusal {
            Error::NoAddress {
                network: named,
                detail,
            } => {
                assert_eq!(named, network);
                assert!(detail.contains("leased or reserved"), "{detail}");
            }
            other => panic!("expected a refusal naming the network, got {other:?}"),
        }
    }

    // Each network handed out its own three, and the first network's
    // clients hold nothing in the second.
    let view = fixture.store.read().await.unwrap();
    assert_eq!(view.leases(ALPHA).await.unwrap().len(), 3);
    assert_eq!(view.leases(BETA).await.unwrap().len(), 3);
    drop(view);

    assert_eq!(fixture.store.cross_network_answers(), 0);
}

#[tokio::test]
async fn the_address_a_client_already_holds_is_the_first_thing_considered() {
    let fixture = TwoNetworks::new("lease-order-held").await;
    let one = client(MAC_ONE);

    // The first step of the specified order. The client holds .15,
    // the pool's lowest free address is .10, and the client even asks
    // for .11 -- and it keeps .15, with the lease id it already had,
    // because an address a client holds outranks both the pool and
    // what it asked for.
    let held = take(&fixture, ALPHA, &one, in_pool(15), DAY).await;

    let again = allocate(&fixture, ALPHA, &one, Some(in_pool(11))).await;

    assert_eq!(again.address, in_pool(15));
    assert_eq!(again.lease_id, held.lease_id);
    assert!(again.cursor != held.cursor);
    assert_eq!(again.acquired_at, held.acquired_at);
}

#[tokio::test]
async fn the_address_a_client_held_until_it_lapsed_comes_back_before_the_pool_does() {
    let fixture = TwoNetworks::new("lease-order-previous").await;
    let one = client(MAC_ONE);

    // The second step of the specified order, and the one this plan's
    // own summary of it left out. The client held .15; the lease has
    // lapsed; nothing has swept it; the pool's lowest free address is
    // .10. The specification says it gets .15 back.
    let first = take(&fixture, ALPHA, &one, in_pool(15), DAY).await;
    fixture.clock.advance(DAY + 1);

    let again = allocate(&fixture, ALPHA, &one, None).await;

    assert_eq!(again.address, in_pool(15));

    // A new lease id, because the address was free in the interim and
    // the holding that ended is not the holding that begins. A
    // consumer comparing ids is told that, where a kept id would have
    // claimed a continuity the store cannot vouch for.
    assert_ne!(again.lease_id, first.lease_id);
    assert_eq!(again.acquired_at, FIXTURE_NOW + DAY + 1);

    // And .10 really was free: somebody else gets it.
    let other = allocate(&fixture, ALPHA, &client(MAC_TWO), None).await;
    assert_eq!(other.address, in_pool(10));
}

#[tokio::test]
async fn an_address_a_binding_has_since_reserved_does_not_come_back_to_its_old_client() {
    let fixture = TwoNetworks::new("lease-previous-reserved").await;
    let one = client(MAC_ONE);

    // The client held .15 in both networks and let both lapse. While
    // it was away an operator reserved .15 in the first network for a
    // different machine, which is allowed precisely because nothing
    // holds the address any more.
    take(&fixture, ALPHA, &one, in_pool(15), DAY).await;
    take(&fixture, BETA, &one, in_pool(15), DAY).await;
    fixture.clock.advance(DAY + 1);
    configure(
        &fixture,
        ALPHA,
        &selector(SelectorKind::Mac, MAC_TWO),
        in_pool(15),
    )
    .await;

    // So the second step of the order no longer applies in the first
    // network: the address the client used to have is not one the
    // pool may hand out, and handing it back would be handing out
    // somebody else's reservation. The pool answers instead.
    assert_eq!(
        allocate(&fixture, ALPHA, &one, None).await.address,
        in_pool(10)
    );

    // Nothing was reserved in the second network, so there the same
    // client does get its old address back -- which is what makes the
    // assertion above about the reservation rather than about the
    // step.
    assert_eq!(
        allocate(&fixture, BETA, &one, None).await.address,
        in_pool(15)
    );
}

#[tokio::test]
async fn the_address_a_client_asks_for_is_given_only_if_nothing_holds_it() {
    let fixture = TwoNetworks::new("lease-order-requested").await;

    // The third step: .18 rather than the pool's .10, because the
    // client asked.
    let asked = allocate(&fixture, ALPHA, &client(MAC_ONE), Some(in_pool(18))).await;
    assert_eq!(asked.address, in_pool(18));

    // And the fourth step catches a client that asks for an address
    // somebody else holds. The request is considered at its place in
    // the order and no higher: asking is not a way past a lease.
    let refused = allocate(&fixture, ALPHA, &client(MAC_TWO), Some(in_pool(18))).await;
    assert_eq!(refused.address, in_pool(10));

    // An address inside no range is not valid to ask for either, and
    // falls through the same way.
    let outside = allocate(
        &fixture,
        ALPHA,
        &client(MAC_THREE),
        Some(Ipv4Addr::new(10, 0, 9, 9)),
    )
    .await;
    assert_eq!(outside.address, in_pool(11));
}

#[tokio::test]
async fn the_pool_does_not_offer_an_address_a_binding_reserves() {
    let fixture = TwoNetworks::new("lease-skips-bindings").await;
    repool(&fixture, in_pool(10), in_pool(12)).await;

    // Not in the specification, and this project's for a plain
    // reason: an address reserved for a machine that happens to be
    // switched off is an address the pool must not hand to somebody
    // else, or the reservation becomes a conflict the moment the
    // machine comes back.
    configure(
        &fixture,
        ALPHA,
        &selector(SelectorKind::Mac, MAC_THREE),
        in_pool(10),
    )
    .await;

    assert_eq!(
        allocate(&fixture, ALPHA, &client(MAC_ONE), None)
            .await
            .address,
        in_pool(11)
    );

    // The other network has no such reservation, so the same pool
    // starts where it always did -- which is the assertion that the
    // skip is scoped to the network that configured it.
    assert_eq!(
        allocate(&fixture, BETA, &client(MAC_ONE), None)
            .await
            .address,
        in_pool(10)
    );
}

#[tokio::test]
async fn a_network_with_no_range_allocates_nothing_and_says_which_network() {
    let fixture = TwoNetworks::new("lease-no-range").await;

    for network in [ALPHA, BETA] {
        let view = fixture.store.read().await.unwrap();
        let range = view.address_range(network, POOL).await.unwrap().unwrap();
        drop(view);

        fixture
            .store
            .delete_address_range(&OPERATOR, network, POOL, &range.cursor)
            .await
            .unwrap();
    }

    let refusal = fixture
        .store
        .allocate_lease(&OPERATOR, ALPHA, &client(MAC_ONE), None, DAY, None)
        .await
        .unwrap_err();

    match &refusal {
        Error::NoAddress { network, detail } => {
            assert_eq!(network, ALPHA);
            assert!(detail.contains("no address range"), "{detail}");
        }
        other => panic!("expected a refusal naming the network, got {other:?}"),
    }

    // A network with no range is not broken, which is the point of
    // the message saying which of the two causes it was: every
    // address in it is one somebody else chose, and asserting one is
    // how a client gets it.
    let asserted = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;
    assert_eq!(asserted.address, in_pool(50));
}

#[tokio::test]
async fn an_address_is_held_up_to_its_instant_and_allocatable_from_it_without_a_sweep() {
    let fixture = TwoNetworks::new("lease-lazy-expiry").await;
    repool(&fixture, in_pool(50), in_pool(50)).await;

    // A pool of exactly one address, so that whether the second
    // client gets an address at all is the whole of whether the first
    // client's lease still holds it.
    let first = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;
    assert_eq!(first.expires_at, FIXTURE_NOW + DAY);

    // One second before the instant: still held, and the pool has
    // nothing to offer.
    fixture.clock.advance(DAY - 1);
    assert!(
        !read_lease(&fixture, ALPHA, in_pool(50))
            .await
            .unwrap()
            .expired
    );
    assert!(
        fixture
            .store
            .allocate_lease(&OPERATOR, ALPHA, &client(MAC_TWO), None, DAY, None)
            .await
            .is_err()
    );

    // The instant itself: expired. Read, not swept -- the row is
    // still there, and nothing has run that could have removed it.
    fixture.clock.advance(1);
    let lapsed = read_lease(&fixture, ALPHA, in_pool(50))
        .await
        .expect("the row is still there, unswept");
    assert!(lapsed.expired);
    assert_eq!(lapsed.expires_at, FIXTURE_NOW + DAY);
    assert_eq!(lapsed.lease_id, first.lease_id);

    // And the history says so: one lease event, the acquisition, and
    // nothing announcing an expiry. This is the assertion that makes
    // the next one mean something.
    let behind = fixture.behind_the_store();
    assert_eq!(lease_events(&behind).len(), 1);
    drop(behind);

    // So the allocation below is not relying on a sweeper having run,
    // because no sweeper has run and the store has not been asked to
    // pretend one did.
    let second = allocate(&fixture, ALPHA, &client(MAC_TWO), None).await;
    assert_eq!(second.address, in_pool(50));
    assert_ne!(second.lease_id, first.lease_id);
    assert_eq!(
        second.holder,
        selector(SelectorKind::Mac, MAC_TWO),
        "the address went to the client that asked for it"
    );

    // The other network's identical pool was never touched by any of
    // this.
    assert!(read_lease(&fixture, BETA, in_pool(50)).await.is_none());
    assert_eq!(fixture.store.cross_network_answers(), 0);
}

#[tokio::test]
async fn a_renewal_keeps_the_lease_id() {
    let fixture = TwoNetworks::new("lease-renewal").await;
    let one = client(MAC_ONE);

    let first = take(&fixture, ALPHA, &one, in_pool(50), DAY).await;
    assert_eq!(
        first.lease_id, first.cursor,
        "a lease just acquired was acquired at the position it was written at"
    );

    fixture.clock.advance(10);
    let renewed = fixture
        .store
        .renew_lease(&OPERATOR, ALPHA, in_pool(50), &one, DAY, None)
        .await
        .unwrap();

    let after = read_lease(&fixture, ALPHA, in_pool(50))
        .await
        .expect("the renewed lease");

    // The holder has not changed, so neither has the lease id -- and
    // that is the whole of what a consumer reads a lease id for.
    assert_eq!(after.lease_id, first.lease_id);
    assert_eq!(after.acquired_at, first.acquired_at);

    // What did change: the term, and the position of the last write.
    assert_eq!(after.expires_at, FIXTURE_NOW + 10 + DAY);
    assert_eq!(after.cursor, renewed);
    assert_ne!(after.cursor, after.lease_id);
}

#[tokio::test]
async fn a_reassignment_changes_the_lease_id() {
    let fixture = TwoNetworks::new("lease-reassignment").await;

    let first = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;

    fixture
        .store
        .revoke_lease(&OPERATOR, ALPHA, in_pool(50), &first.cursor)
        .await
        .unwrap();
    let second = take(&fixture, ALPHA, &client(MAC_TWO), in_pool(50), DAY).await;

    // A different client, so a different lease id, which is how a
    // consumer tells this from a renewal without comparing
    // timestamps.
    assert_ne!(second.lease_id, first.lease_id);
    assert!(second.lease_id.sequence() > first.lease_id.sequence());

    // The same client coming back after its own lease lapsed also
    // gets a new id, and that is deliberate rather than incidental:
    // the address was free in between, so the holding ended, and a
    // kept id would claim a continuity the store cannot vouch for.
    fixture.clock.advance(DAY + 1);
    let again = take(&fixture, ALPHA, &client(MAC_TWO), in_pool(50), DAY).await;
    assert_ne!(again.lease_id, second.lease_id);
}

#[tokio::test]
async fn an_address_another_client_holds_is_refused_and_names_the_holder() {
    let fixture = TwoNetworks::new("lease-conflict").await;

    let held = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;

    let refusal = fixture
        .store
        .acquire_lease(&OPERATOR, ALPHA, &client(MAC_TWO), in_pool(50), DAY, None)
        .await
        .unwrap_err();

    match &refusal {
        Error::Conflict { kind, id, held_by } => {
            assert_eq!(*kind, "lease");
            assert_eq!(id, &in_pool(50).to_string());
            assert!(held_by.contains(MAC_ONE), "{held_by}");
            assert!(held_by.contains(&held.lease_id.to_string()), "{held_by}");
        }
        other => panic!("expected a refusal naming the holder, got {other:?}"),
    }

    // And nothing moved: the refusal is a refusal, not a race the
    // second client might win on a retry.
    assert_eq!(
        read_lease(&fixture, ALPHA, in_pool(50)).await.unwrap(),
        held
    );

    // The same address in the other network is nobody's, so the
    // second client has it there.
    take(&fixture, BETA, &client(MAC_TWO), in_pool(50), DAY).await;
}

#[tokio::test]
async fn a_lease_stays_its_clients_own_when_the_client_presents_more_than_it_did() {
    let fixture = TwoNetworks::new("lease-holder-grows").await;

    // Acquired presenting a hardware address alone, which is what
    // most clients do.
    let first = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;
    assert_eq!(first.holder, selector(SelectorKind::Mac, MAC_ONE));

    // The same client, now also presenting a client identifier. It is
    // the same client, so its lease is still its own: the question is
    // whether it still presents the attribute the lease was recorded
    // against, not whether that attribute is still the
    // highest-precedence thing it has.
    let richer = client(MAC_ONE)
        .with(SelectorKind::ClientId, "01:de:ad:be:ef")
        .unwrap();
    fixture
        .store
        .renew_lease(&OPERATOR, ALPHA, in_pool(50), &richer, DAY, None)
        .await
        .expect("the same client renewing its own lease");
    assert_eq!(
        read_lease(&fixture, ALPHA, in_pool(50))
            .await
            .unwrap()
            .lease_id,
        first.lease_id
    );

    // A client presenting a different hardware address is a different
    // client and is refused.
    assert!(matches!(
        fixture
            .store
            .renew_lease(&OPERATOR, ALPHA, in_pool(50), &client(MAC_TWO), DAY, None)
            .await,
        Err(Error::Conflict { .. })
    ));
}

#[tokio::test]
async fn a_lease_is_recorded_against_the_highest_precedence_attribute_presented() {
    let fixture = TwoNetworks::new("lease-holder-precedence").await;
    let everything = presenting_everything();

    let lease = take(&fixture, ALPHA, &everything, in_pool(50), DAY).await;

    // The published order, applied to a lease rather than to a
    // lookup, so that a client is identified the same way whether it
    // is being matched against configuration or being given an
    // address. The top of that order is not this project's choice: a
    // client that supplies a client identifier must be identified by
    // it.
    assert_eq!(lease.holder.kind(), SelectorKind::ClientId);

    let view = fixture.store.read().await.unwrap();
    assert_eq!(
        view.leases_held_by(ALPHA, &everything).await.unwrap().len(),
        1
    );

    // The consequence, asserted rather than left to be discovered: a
    // client that stops presenting its identifier is not recognised
    // as the holder of this lease. That is the protocol's own
    // warning about keying on a hardware address, in reverse, and it
    // is the honest behaviour -- the store cannot know that two
    // identities are one machine.
    assert!(
        view.leases_held_by(ALPHA, &client(PRESENTED[2].1))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn what_a_client_holds_is_a_list_answered_inside_one_network() {
    let fixture = TwoNetworks::new("lease-held-by").await;
    let one = client(MAC_ONE);

    // A client holding two addresses at once is the case that makes
    // the client the wrong key for a lease and the address the right
    // one: during a renumber it legitimately has both.
    take(&fixture, ALPHA, &one, in_pool(51), DAY).await;
    take(&fixture, ALPHA, &one, in_pool(50), DAY).await;
    take(&fixture, BETA, &one, in_pool(50), DAY).await;

    let view = fixture.store.read().await.unwrap();

    let held = view.leases_held_by(ALPHA, &one).await.unwrap();
    assert_eq!(held.len(), 2);
    assert_eq!(held[0].address, in_pool(50));
    assert_eq!(held[1].address, in_pool(51));
    for lease in &held {
        assert_eq!(lease.network, ALPHA);
    }

    // The other network's lease on the same address, for the same
    // client, is a different lease and is not in this answer.
    let elsewhere = view.leases_held_by(BETA, &one).await.unwrap();
    assert_eq!(elsewhere.len(), 1);
    assert_ne!(elsewhere[0].lease_id, held[0].lease_id);

    // A client that holds nothing holds nothing, which is an answer
    // rather than a failure.
    assert!(
        view.leases_held_by(ALPHA, &client(MAC_TWO))
            .await
            .unwrap()
            .is_empty()
    );
    drop(view);

    assert_eq!(fixture.store.cross_network_answers(), 0);
}

#[tokio::test]
async fn a_client_presenting_nothing_cannot_hold_a_lease() {
    let fixture = TwoNetworks::new("lease-anonymous").await;

    // A lookup for an identity presenting nothing is a legitimate
    // question -- it asks what a completely unknown client would be
    // answered. A lease is not: it would be held by nobody, and no
    // query could ever find it again.
    let refusal = fixture
        .store
        .allocate_lease(&OPERATOR, ALPHA, &ClientIdentity::new(), None, DAY, None)
        .await
        .unwrap_err();

    assert!(matches!(refusal, Error::Invalid { .. }), "{refusal:?}");
}

#[tokio::test]
async fn a_lease_that_would_expire_as_it_was_taken_is_refused() {
    let fixture = TwoNetworks::new("lease-zero-duration").await;

    for duration in [0, -1] {
        let refusal = fixture
            .store
            .acquire_lease(
                &OPERATOR,
                ALPHA,
                &client(MAC_ONE),
                in_pool(50),
                duration,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(refusal, Error::Invalid { .. }), "{refusal:?}");
    }

    assert!(read_lease(&fixture, ALPHA, in_pool(50)).await.is_none());
}

#[tokio::test]
async fn a_renewal_of_a_lapsed_lease_is_refused_rather_than_quietly_reacquiring() {
    let fixture = TwoNetworks::new("lease-renew-lapsed").await;
    let one = client(MAC_ONE);

    let first = take(&fixture, ALPHA, &one, in_pool(50), DAY).await;
    fixture.clock.advance(DAY);

    let refusal = fixture
        .store
        .renew_lease(&OPERATOR, ALPHA, in_pool(50), &one, DAY, None)
        .await
        .unwrap_err();

    match &refusal {
        Error::NotFound { kind, id } => {
            assert_eq!(*kind, "lease");
            assert!(id.contains("still live"), "{id}");
        }
        other => panic!("expected a refusal that there is no live lease, got {other:?}"),
    }
    // The whole sentence, because the kind and the identifier are
    // rendered together and a refusal that read "there is no lease a
    // live lease on ..." passed every assertion that looked at one
    // half of it.
    assert_eq!(
        refusal.to_string(),
        format!(
            "there is no lease {} in the network {ALPHA} that is still live",
            in_pool(50)
        )
    );

    // The row is untouched, so the refusal cost nothing and the
    // client's own address is still the one it used to have -- which
    // is what the next allocation gives it back.
    let unchanged = read_lease(&fixture, ALPHA, in_pool(50)).await.unwrap();
    assert_eq!(unchanged.expires_at, first.expires_at);
    assert_eq!(unchanged.cursor, first.cursor);

    let again = allocate(&fixture, ALPHA, &one, None).await;
    assert_eq!(again.address, in_pool(50));
    assert_ne!(again.lease_id, first.lease_id);
}

#[tokio::test]
async fn a_revocation_computed_from_a_stale_position_is_refused() {
    let fixture = TwoNetworks::new("lease-revoke-stale").await;
    let one = client(MAC_ONE);

    let first = take(&fixture, ALPHA, &one, in_pool(50), DAY).await;
    fixture.clock.advance(10);
    fixture
        .store
        .renew_lease(&OPERATOR, ALPHA, in_pool(50), &one, DAY, None)
        .await
        .unwrap();

    // The operator read the lease, the client renewed it, and the
    // revocation was computed from a state the lease has left.
    let refusal = fixture
        .store
        .revoke_lease(&OPERATOR, ALPHA, in_pool(50), &first.cursor)
        .await
        .unwrap_err();
    assert!(matches!(refusal, Error::Changed { .. }), "{refusal:?}");

    assert!(read_lease(&fixture, ALPHA, in_pool(50)).await.is_some());
}

#[tokio::test]
async fn a_lapsed_lease_may_be_revoked_rather_than_waited_out() {
    let fixture = TwoNetworks::new("lease-revoke-lapsed").await;

    let first = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;
    fixture.clock.advance(DAY + 1);

    // Nothing holds the address, but the row is still there. Removing
    // it deliberately is a thing a caller can do rather than
    // something only a sweep can.
    fixture
        .store
        .revoke_lease(&OPERATOR, ALPHA, in_pool(50), &first.cursor)
        .await
        .unwrap();

    assert!(read_lease(&fixture, ALPHA, in_pool(50)).await.is_none());

    // And the client no longer has an address to come back to, so the
    // pool answers instead.
    let again = allocate(&fixture, ALPHA, &client(MAC_ONE), None).await;
    assert_eq!(again.address, in_pool(10));
}

#[tokio::test]
async fn a_binding_against_a_leased_address_is_refused_and_names_the_lease() {
    let fixture = TwoNetworks::new("binding-over-lease").await;
    let held = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;
    let two = selector(SelectorKind::Mac, MAC_TWO);

    // "Create this binding only if no lease holds the address",
    // which is a property of the write rather than a second method
    // beside it: there is no unchecked create for a caller to reach
    // for.
    let refusal = fixture
        .store
        .create_binding(&OPERATOR, ALPHA, &two, in_pool(50), None)
        .await
        .unwrap_err();

    match &refusal {
        Error::Conflict { kind, held_by, .. } => {
            assert_eq!(*kind, "binding");
            assert!(held_by.contains(MAC_ONE), "{held_by}");
            assert!(held_by.contains(&held.lease_id.to_string()), "{held_by}");
        }
        other => panic!("expected a conflict naming the lease, got {other:?}"),
    }

    // The same binding in the other network is not a conflict,
    // because the lease that stands in the way is the first
    // network's.
    let elsewhere = configure(&fixture, BETA, &two, in_pool(50)).await;
    assert_eq!(elsewhere.address, in_pool(50));

    // A binding moved onto a leased address is refused for the same
    // reason. The check is on where the binding is going, so moving
    // one away from a leased address is not refused.
    let moving = configure(&fixture, ALPHA, &two, in_pool(60)).await;
    assert!(matches!(
        fixture
            .store
            .update_binding(&OPERATOR, ALPHA, &two, &moving.cursor, in_pool(50), None)
            .await,
        Err(Error::Conflict { .. })
    ));

    // A lapsed lease does not stand in the way of either. Nothing
    // holds the address, and refusing on the strength of a row no
    // sweep has reached yet would make a binding's acceptance depend
    // on a sweeper having run.
    fixture.clock.advance(DAY + 1);
    fixture
        .store
        .update_binding(&OPERATOR, ALPHA, &two, &moving.cursor, in_pool(50), None)
        .await
        .expect("a lapsed lease is not in the way");
}

#[tokio::test]
async fn a_binding_may_revoke_the_lease_in_its_way_as_one_operation() {
    let fixture = TwoNetworks::new("binding-revoking-lease").await;
    let held = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;
    take(&fixture, BETA, &client(MAC_ONE), in_pool(50), DAY).await;
    let two = selector(SelectorKind::Mac, MAC_TWO);

    let at = fixture
        .store
        .create_binding_revoking_lease(
            &OPERATOR,
            ALPHA,
            &two,
            in_pool(50),
            Some("till-one"),
            &held.lease_id,
        )
        .await
        .expect("the binding, and the lease taken for it");

    // Both halves happened: the lease is gone and the binding is
    // there, at the position the write reported.
    assert!(read_lease(&fixture, ALPHA, in_pool(50)).await.is_none());
    let view = fixture.store.read().await.unwrap();
    let binding = view
        .binding(ALPHA, &two)
        .await
        .unwrap()
        .expect("the binding");
    assert_eq!(binding.address, in_pool(50));
    assert_eq!(binding.cursor, at);
    drop(view);

    // Two events, the revocation and then the binding, so the
    // position this write reported is the later of the two and a
    // consumer resuming from it has both.
    let behind = fixture.behind_the_store();
    let all = events(&behind);
    let last_two = &all[all.len() - 2..];
    assert_eq!(last_two[0].2, "lease");
    assert_eq!(
        last_two[0].4, None,
        "a revocation is an event with no state"
    );
    assert_eq!(last_two[1].2, "binding");
    assert_eq!(last_two[1].0, i64::try_from(at.sequence()).unwrap());
    drop(behind);

    // The other network's lease on the same address was not part of
    // this operation and is still held.
    assert!(read_lease(&fixture, BETA, in_pool(50)).await.is_some());
}

#[tokio::test]
async fn a_binding_that_cannot_be_written_leaves_the_lease_it_was_to_revoke_in_place() {
    let fixture = TwoNetworks::new("binding-revoking-rollback").await;
    let held = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;
    let two = selector(SelectorKind::Mac, MAC_TWO);

    // The selector already has a binding, so the create below is
    // refused -- after the revocation in the same transaction has
    // already run.
    configure(&fixture, ALPHA, &two, in_pool(60)).await;

    let refusal = fixture
        .store
        .create_binding_revoking_lease(&OPERATOR, ALPHA, &two, in_pool(50), None, &held.lease_id)
        .await
        .unwrap_err();
    assert!(matches!(refusal, Error::Conflict { .. }), "{refusal:?}");

    // This is what makes it one operation rather than two. The
    // revocation rolled back with the binding that justified it, so
    // there is no state in which an address was taken from a client
    // and nothing was written in its place.
    assert_eq!(
        read_lease(&fixture, ALPHA, in_pool(50)).await.unwrap(),
        held
    );

    // And no event claims otherwise.
    let behind = fixture.behind_the_store();
    assert_eq!(lease_events(&behind).len(), 1);
}

#[tokio::test]
async fn a_binding_cannot_revoke_a_lease_that_has_changed_holder() {
    let fixture = TwoNetworks::new("binding-revoking-stale").await;

    let first = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;
    fixture
        .store
        .revoke_lease(&OPERATOR, ALPHA, in_pool(50), &first.cursor)
        .await
        .unwrap();
    let second = take(&fixture, ALPHA, &client(MAC_TWO), in_pool(50), DAY).await;

    // The caller was told about one lease and is asking for that one
    // to be taken. A different client holds the address now, which is
    // exactly the change the lease id exists to report.
    let refusal = fixture
        .store
        .create_binding_revoking_lease(
            &OPERATOR,
            ALPHA,
            &selector(SelectorKind::Mac, MAC_THREE),
            in_pool(50),
            None,
            &first.lease_id,
        )
        .await
        .unwrap_err();
    assert!(matches!(refusal, Error::Changed { .. }), "{refusal:?}");

    assert_eq!(
        read_lease(&fixture, ALPHA, in_pool(50)).await.unwrap(),
        second
    );

    // A renewal in between does not invalidate the instruction, the
    // id being unchanged by one.
    fixture.clock.advance(10);
    fixture
        .store
        .renew_lease(&OPERATOR, ALPHA, in_pool(50), &client(MAC_TWO), DAY, None)
        .await
        .unwrap();
    fixture
        .store
        .create_binding_revoking_lease(
            &OPERATOR,
            ALPHA,
            &selector(SelectorKind::Mac, MAC_THREE),
            in_pool(50),
            None,
            &second.lease_id,
        )
        .await
        .expect("a renewal is not a change of holder");
}

#[tokio::test]
async fn a_sweep_announces_the_expiries_that_had_already_happened_and_nothing_else() {
    let fixture = TwoNetworks::new("lease-sweep").await;

    let lapsing = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;
    take(&fixture, ALPHA, &client(MAC_TWO), in_pool(51), DAY * 3).await;
    take(&fixture, BETA, &client(MAC_ONE), in_pool(50), DAY).await;

    fixture.clock.advance(DAY + 1);

    let (at, swept) = fixture
        .store
        .sweep_expired_leases(&OPERATOR, ALPHA)
        .await
        .unwrap();

    // Exactly the leases whose instant had passed, in the network
    // asked about. The second network's identical lease has lapsed
    // too and is not this sweep's business: the sweep is scoped like
    // every other operation here.
    assert_eq!(swept.len(), 1);
    assert_eq!(swept[0].address, in_pool(50));
    assert_eq!(swept[0].lease_id, lapsing.lease_id);
    assert!(swept[0].expired);

    assert!(read_lease(&fixture, ALPHA, in_pool(50)).await.is_none());
    assert!(read_lease(&fixture, ALPHA, in_pool(51)).await.is_some());
    assert!(read_lease(&fixture, BETA, in_pool(50)).await.is_some());

    // The point of the whole operation: an event saying the address
    // was given up, which a consumer watching the history would
    // otherwise have had to infer by comparing an instant against its
    // own clock.
    let behind = fixture.behind_the_store();
    let announced: Vec<_> = lease_events(&behind)
        .into_iter()
        .filter(|(_, network, _, state)| network == ALPHA && state.is_none())
        .collect();
    assert_eq!(announced.len(), 1);
    assert_eq!(announced[0].2, in_pool(50).to_string());
    assert_eq!(
        announced[0].0,
        i64::try_from(at.expect("a position").sequence()).unwrap()
    );
    drop(behind);

    // A second sweep has nothing to do, writes nothing, and reports
    // no position -- because a sweep that removed nothing has no
    // position to report and inventing one would be a lie.
    let (nothing, empty) = fixture
        .store
        .sweep_expired_leases(&OPERATOR, ALPHA)
        .await
        .unwrap();
    assert!(nothing.is_none());
    assert!(empty.is_empty());
}

#[tokio::test]
async fn a_lease_is_committed_before_the_caller_is_told_about_it() {
    let fixture = TwoNetworks::new("lease-durability").await;

    let lease = allocate(&fixture, ALPHA, &client(MAC_ONE), None).await;

    // The caller has the lease. Another connection to the same
    // database can see only what has been committed, so finding the
    // lease through one is the assertion that the commit had already
    // happened when the value above was returned -- which is the
    // order the whole design turns on, because the value above is
    // what a front-end would acknowledge to a client.
    let second = fixture.second_store().await;
    let view = second.read().await.unwrap();
    let durable = view
        .lease(ALPHA, lease.address)
        .await
        .unwrap()
        .expect("the lease, through a connection that only sees commits");

    assert_eq!(durable, lease);
    drop(view);
    drop(second);
}

#[tokio::test]
async fn every_lease_write_leaves_one_event_carrying_its_whole_post_state() {
    let fixture = TwoNetworks::new("lease-events").await;
    let one = client(MAC_ONE);

    let lease = take(&fixture, ALPHA, &one, in_pool(50), DAY).await;

    let behind = fixture.behind_the_store();
    let written = lease_events(&behind);
    assert_eq!(written.len(), 1);

    let (seq, network, id, state) = &written[0];
    assert_eq!(network, ALPHA);
    assert_eq!(id, &in_pool(50).to_string());
    assert_eq!(*seq, i64::try_from(lease.cursor.sequence()).unwrap());

    // The whole post-state, including the lease id -- which for an
    // acquisition is this event's own position, and is in the payload
    // anyway because it is the field a consumer reads the state for.
    let state = state.as_ref().expect("a post-state");
    assert!(state.contains(&format!("\"lease_id\":{seq}")), "{state}");
    assert!(
        state.contains(&format!("\"address\":{}", u32::from(in_pool(50)))),
        "{state}"
    );
    assert!(state.contains("\"holder_kind\":\"mac\""), "{state}");
    assert!(
        state.contains(&format!("\"holder_value\":\"{MAC_ONE}\"")),
        "{state}"
    );
    assert!(
        state.contains(&format!("\"expires_at\":{}", FIXTURE_NOW + DAY)),
        "{state}"
    );
    drop(behind);

    // A renewal's event carries the id it kept, which is an earlier
    // position than its own.
    fixture.clock.advance(10);
    let renewed = fixture
        .store
        .renew_lease(&OPERATOR, ALPHA, in_pool(50), &one, DAY, None)
        .await
        .unwrap();

    let behind = fixture.behind_the_store();
    let written = lease_events(&behind);
    assert_eq!(written.len(), 2);
    assert_eq!(written[1].0, i64::try_from(renewed.sequence()).unwrap());
    let state = written[1].3.as_ref().expect("a post-state");
    assert!(
        state.contains(&format!("\"lease_id\":{}", lease.lease_id.sequence())),
        "{state}"
    );
}

#[tokio::test]
async fn a_network_with_a_lease_on_it_will_not_be_removed() {
    let fixture = TwoNetworks::new("lease-blocks-delete").await;
    let lease = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;

    let view = fixture.store.read().await.unwrap();
    let network = view.network(ALPHA).await.unwrap().expect("the network");
    let range = view.address_range(ALPHA, POOL).await.unwrap().unwrap();
    let attachment = view
        .attachment(ALPHA, ALPHA_NAMESPACE, IFNAME)
        .await
        .unwrap()
        .unwrap();
    drop(view);

    fixture
        .store
        .detach_interface(
            &OPERATOR,
            ALPHA,
            ALPHA_NAMESPACE,
            IFNAME,
            &attachment.cursor,
        )
        .await
        .unwrap();
    fixture
        .store
        .delete_address_range(&OPERATOR, ALPHA, POOL, &range.cursor)
        .await
        .unwrap();

    // A lease is a child like any other, and a network that still has
    // one refuses to be deleted rather than quietly discarding an
    // address somebody is using.
    let refusal = fixture
        .store
        .delete_network(&OPERATOR, ALPHA, &network.cursor)
        .await
        .unwrap_err();
    match &refusal {
        Error::Conflict { held_by, .. } => assert!(held_by.contains("lease"), "{held_by}"),
        other => panic!("expected a conflict naming what is in the way, got {other:?}"),
    }

    fixture
        .store
        .revoke_lease(&OPERATOR, ALPHA, in_pool(50), &lease.cursor)
        .await
        .unwrap();
    fixture
        .store
        .delete_network(&OPERATOR, ALPHA, &network.cursor)
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    assert!(view.network(ALPHA).await.unwrap().is_none());
    assert!(view.network(BETA).await.unwrap().is_some());
}

// ---------------------------------------------------------------------
// The history, the bound on it, and the digest.
// ---------------------------------------------------------------------

/// Long enough that a test of the count bound is not quietly a test
/// of the age bound.
const A_YEAR: u64 = 365 * 86_400;

/// The position before everything, which is what a consumer that has
/// read the whole history from the beginning would have presented
/// before the first write.
fn start(fixture: &TwoNetworks) -> Cursor {
    Cursor::new(fixture.store.epoch(), 0)
}

/// A history that could be resumed, or a failure naming what came
/// back instead.
fn resumed(history: History) -> (Vec<Event>, Cursor) {
    match history {
        History::Resumed { events, cursor } => (events, cursor),
        other => panic!("expected a resumable history, got {other:?}"),
    }
}

/// How many of these events describe one resource in one network.
///
/// The question every "exactly once" assertion here is really asking:
/// a consumer applies events by resource, so a write delivered twice
/// and a write delivered never are both counted here.
fn occurrences(events: &[Event], network: &str, resource_id: &str) -> usize {
    events
        .iter()
        .filter(|event| event.network == network && event.resource_id == resource_id)
        .count()
}

/// Every position still in the log, oldest first, read with the engine
/// because the bound is a property of the table rather than of any
/// answer the store gives.
fn retained(connection: &Connection) -> Vec<i64> {
    let mut statement = connection
        .prepare("SELECT seq FROM event_log ORDER BY seq")
        .unwrap();
    let rows = statement.query_map([], |row| row.get(0)).unwrap();

    rows.map(|row| row.unwrap()).collect()
}

/// How far the log says it has been truncated.
fn evicted_through(connection: &Connection) -> i64 {
    connection
        .query_row(
            "SELECT evicted_through FROM event_history WHERE id = 1",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

#[tokio::test]
async fn a_snapshot_is_a_consistent_view_and_a_resume_joins_it_exactly_once() {
    let fixture = TwoNetworks::new("snapshot-resume").await;
    let reserved = selector(SelectorKind::Mac, SHARED_MAC);
    let id = format!("mac:{SHARED_MAC}");

    let view = fixture.store.read().await.unwrap();
    let before = view.snapshot(ALPHA).await.unwrap();
    let at = before.cursor.clone();

    // The snapshot's position is the view's, which is what makes it
    // the position to resume at rather than a position near it.
    assert_eq!(view.cursor(), &at);
    assert_eq!(occurrences(&before.events, ALPHA, &id), 0);

    // A writer commits while the view is held.
    let written = fixture
        .store
        .create_binding(&OPERATOR, ALPHA, &reserved, in_pool(50), None)
        .await
        .unwrap();
    assert!(written.sequence() > at.sequence());

    // The same view, asked again after that commit, gives the same
    // snapshot. This is the half that cannot be got by walking the
    // tables as they change: a snapshot that moved would deliver the
    // write below twice, and one that was assembled read by read
    // could contain half of it.
    let after = view.snapshot(ALPHA).await.unwrap();
    assert_eq!(before, after);

    // And the view's own history after its own position is empty, for
    // the same reason: the position it reports is exactly where its
    // snapshot ends.
    let (nothing, reached) = resumed(view.history(ALPHA, &at).await.unwrap());
    assert!(nothing.is_empty(), "{nothing:?}");
    assert_eq!(reached, at);
    drop(view);

    // Resuming from the snapshot's position delivers the write, once.
    let later = fixture.store.read().await.unwrap();
    let (events, reached) = resumed(later.history(ALPHA, &at).await.unwrap());
    assert_eq!(occurrences(&events, ALPHA, &id), 1);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].cursor, written);
    assert_eq!(events[0].kind, EventKind::Binding);
    assert_eq!(events[0].network, ALPHA);
    assert!(events[0].state.is_some());

    // No gap either, which is the other half of the join: the event
    // delivered is the one the snapshot did not contain, and nothing
    // sits between the two positions.
    assert_eq!(events[0].cursor.sequence(), at.sequence() + 1);

    // And nothing is delivered twice: from where that read reached,
    // there is nothing more to have.
    let (again, _) = resumed(later.history(ALPHA, &reached).await.unwrap());
    assert!(again.is_empty(), "{again:?}");
}

#[tokio::test]
async fn a_snapshots_events_say_what_the_live_events_said() {
    let fixture = TwoNetworks::new("snapshot-states").await;

    // Every kind, so that the comparison below covers every state
    // this store knows how to write. A kind added to the store and not
    // to this list fails the assertion at the foot of the test rather
    // than being quietly left uncompared.
    configure(
        &fixture,
        ALPHA,
        &selector(SelectorKind::Mac, SHARED_MAC),
        in_pool(60),
    )
    .await;
    take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;
    publish(&fixture, ZONE_TTL).await;
    write_record(&fixture, ALPHA, SHARED_NAME, RecordData::A(ALPHA_ADDRESS)).await;
    write_record(&fixture, BETA, SHARED_NAME, RecordData::A(BETA_ADDRESS)).await;
    fixture
        .store
        .create_upstream_resolver(&OPERATOR, ALPHA, Ipv4Addr::new(192, 168, 1, 1))
        .await
        .unwrap();
    fixture
        .store
        .set_dhcp_option(
            &OPERATOR,
            ALPHA,
            DhcpOptionCode::DomainNameServer,
            "192.168.1.8",
            None,
        )
        .await
        .unwrap();
    fixture
        .store
        .create_forward_name(
            &OPERATOR,
            ALPHA,
            FORWARDED_NAME,
            Ipv4Addr::new(192, 168, 1, 1),
        )
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    let snapshot = view.snapshot(ALPHA).await.unwrap();
    let (events, _) = resumed(view.history(ALPHA, &start(&fixture)).await.unwrap());

    // The state in a snapshot and the state in the event the same
    // write emitted are built by two statements in two modules, and a
    // consumer applies both as descriptions of one resource. A drift
    // between them would have it believing two different things about
    // the same binding, so the two are compared here rather than
    // being kept in step by hand.
    let mut kinds = Vec::new();
    for event in &snapshot.events {
        let live = events
            .iter()
            .rev()
            .find(|candidate| {
                candidate.kind == event.kind
                    && candidate.resource_id == event.resource_id
                    && candidate.network == event.network
            })
            .unwrap_or_else(|| panic!("no event for {:?} {}", event.kind, event.resource_id));

        assert_eq!(event.state, live.state, "{:?}", event.kind);
        assert_eq!(event.cursor, live.cursor, "{:?}", event.kind);

        // The log's actor column and the resource row's `written_by`
        // are the same value written twice by one write, so the two
        // paths have to agree on it as well as on the state.
        assert_eq!(event.actor, live.actor, "{:?}", event.kind);

        // A snapshot says where a resource was last written and not
        // when, a resource row carrying the one and not the other.
        assert!(event.recorded_at.is_none());
        assert_eq!(live.recorded_at, Some(FIXTURE_NOW));

        if !kinds.contains(&event.kind) {
            kinds.push(event.kind);
        }
    }

    for kind in EventKind::ALL {
        assert!(kinds.contains(&kind), "no {kind:?} in the snapshot");
    }
}

#[tokio::test]
async fn a_resume_delivers_the_intermediate_states_and_not_only_the_outcome() {
    let fixture = TwoNetworks::new("intermediate-states").await;

    let view = fixture.store.read().await.unwrap();
    let away = view.cursor().clone();
    drop(view);

    // A client takes an address and gives it up again while the
    // consumer is away. Collapsing these two into nothing would be
    // cheaper and would leave a consumer that was holding the lease
    // never seeing it end.
    let lease = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;
    fixture
        .store
        .revoke_lease(&OPERATOR, ALPHA, in_pool(50), &lease.cursor)
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    let (events, _) = resumed(view.history(ALPHA, &away).await.unwrap());

    let address = in_pool(50).to_string();
    assert_eq!(occurrences(&events, ALPHA, &address), 2);
    assert_eq!(events.len(), 2);
    assert!(events[0].state.is_some(), "the lease was taken");
    assert!(events[1].state.is_none(), "and then given up");
    assert!(events[0].cursor.sequence() < events[1].cursor.sequence());

    // The store's current state says nothing about either, which is
    // why the history has to.
    assert!(view.lease(ALPHA, in_pool(50)).await.unwrap().is_none());
}

#[tokio::test]
async fn a_history_read_scoped_to_one_network_sees_only_its_own_events() {
    let fixture = TwoNetworks::new("scoped-history").await;
    let shared = selector(SelectorKind::Mac, SHARED_MAC);
    let id = format!("mac:{SHARED_MAC}");

    let view = fixture.store.read().await.unwrap();
    let at = view.cursor().clone();
    drop(view);

    // The same client, bound to the same address, in both networks:
    // the two events are identical but for the network they name, so
    // a read that leaked between networks could not be told from a
    // correct one by looking at a resource identity.
    let in_alpha = fixture
        .store
        .create_binding(&OPERATOR, ALPHA, &shared, in_pool(50), None)
        .await
        .unwrap();
    let in_beta = fixture
        .store
        .create_binding(&OPERATOR, BETA, &shared, in_pool(50), None)
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();

    let (alpha, _) = resumed(view.history(ALPHA, &at).await.unwrap());
    assert_eq!(alpha.len(), 1);
    assert_eq!(alpha[0].cursor, in_alpha);
    assert_eq!(alpha[0].network, ALPHA);
    assert_eq!(occurrences(&alpha, BETA, &id), 0);

    let (beta, _) = resumed(view.history(BETA, &at).await.unwrap());
    assert_eq!(beta.len(), 1);
    assert_eq!(beta[0].cursor, in_beta);
    assert_eq!(beta[0].network, BETA);
    assert_eq!(occurrences(&beta, ALPHA, &id), 0);

    // Each event names its network even on a read that named one. A
    // handler that learned to infer it from the question is wrong the
    // day the question widens -- as it does here.
    let (both, _) = resumed(view.history_everywhere(&at).await.unwrap());
    assert_eq!(both.len(), 2);
    assert_eq!(both[0].network, ALPHA);
    assert_eq!(both[1].network, BETA);
    assert_eq!(both[0].resource_id, both[1].resource_id);
    assert!(both[0].cursor.sequence() < both[1].cursor.sequence());
    assert_eq!(fixture.store.cross_network_answers(), 0);
}

#[tokio::test]
async fn a_position_the_store_has_evicted_is_told_so_rather_than_handed_nothing() {
    // Two events of history, which the fixture's own six writes have
    // already pushed past. The bound is the mechanism the daemon runs
    // with a larger number.
    let fixture = TwoNetworks::with_retention("evicted", Retention::new(2, A_YEAR).unwrap()).await;
    let early = start(&fixture);

    let view = fixture.store.read().await.unwrap();
    let answer = view.history(ALPHA, &early).await.unwrap();

    match &answer {
        History::Evicted {
            presented,
            evicted_through,
        } => {
            assert_eq!(presented, &early);
            assert_eq!(
                evicted_through.sequence(),
                view.cursor().sequence() - 2,
                "the mark should name the last position that is gone"
            );
            assert_eq!(evicted_through.epoch(), &fixture.store.epoch());
        }
        other => panic!("expected the position to be reported as evicted, got {other:?}"),
    }

    // The thing this answer is not. An empty resume is what a store
    // without a durable low-water mark would have to say here, and it
    // would tell a consumer that has missed six events that it is up
    // to date.
    assert!(!matches!(answer, History::Resumed { .. }));

    // A position inside the window still resumes, and so does the
    // mark itself: what a consumer at a position needs is the events
    // *after* it, so the oldest resumable position is the one the
    // eviction reached, not the one after it.
    let (events, _) = resumed(view.history(ALPHA, view.cursor()).await.unwrap());
    assert!(events.is_empty());

    let at_the_mark = Cursor::new(fixture.store.epoch(), view.cursor().sequence() - 2);
    assert!(matches!(
        view.history(ALPHA, &at_the_mark).await.unwrap(),
        History::Resumed { .. }
    ));
}

#[tokio::test]
async fn a_position_from_another_epoch_is_told_the_epoch_changed() {
    let fixture = TwoNetworks::new("epoch-mismatch").await;

    let view = fixture.store.read().await.unwrap();

    // A position whose sequence number is perfectly plausible here
    // and belongs to a different store's order. Without the epoch
    // this would resume, and the consumer would be handed another
    // history's events under numbers it recognised.
    let elsewhere = Cursor::new(Epoch::for_test("00000000000000000000000000000000"), 1);

    match view.history(ALPHA, &elsewhere).await.unwrap() {
        History::EpochChanged { presented, store } => {
            assert_eq!(&presented, elsewhere.epoch());
            assert_eq!(store, fixture.store.epoch());
        }
        other => panic!("expected the epoch to be reported as changed, got {other:?}"),
    }
}

#[tokio::test]
async fn a_position_the_store_never_issued_is_not_reported_as_evicted() {
    let fixture = TwoNetworks::new("never-issued").await;

    let view = fixture.store.read().await.unwrap();
    let ahead = Cursor::new(fixture.store.epoch(), view.cursor().sequence() + 100);

    // The epoch matches and the position is ahead of everything this
    // store has issued, which is what a restore from a file-level
    // backup looks like from in here: the epoch comes back with the
    // file and the sequence counter comes back wound to where the
    // backup was taken.
    //
    // Reporting it as eviction would say something was discarded when
    // nothing was ever there, and that distinction is the whole
    // reason the low-water mark is recorded rather than inferred.
    match view.history_everywhere(&ahead).await.unwrap() {
        History::NeverIssued { presented, latest } => {
            assert_eq!(presented, ahead);
            assert_eq!(&latest, view.cursor());
        }
        other => panic!("expected the position to be reported as never issued, got {other:?}"),
    }
}

#[tokio::test]
async fn the_history_is_bounded_by_a_count_of_events() {
    let fixture =
        TwoNetworks::with_retention("bound-count", Retention::new(3, A_YEAR).unwrap()).await;

    // The fixture writes six events and the age bound cannot bite for
    // a year, so what is left is the count's doing.
    let behind = fixture.behind_the_store();
    let kept = retained(&behind);
    assert_eq!(kept.len(), 3);

    let view = fixture.store.read().await.unwrap();
    let latest = i64::try_from(view.cursor().sequence()).unwrap();
    assert_eq!(kept, vec![latest - 2, latest - 1, latest]);
    assert_eq!(evicted_through(&behind), latest - 3);
    drop(view);

    // And the window moves with each write rather than being trimmed
    // when something remembers to: one more write, one more eviction.
    fixture
        .store
        .create_network(&OPERATOR, "gamma")
        .await
        .unwrap();

    let kept = retained(&behind);
    assert_eq!(kept.len(), 3);
    assert_eq!(kept[2], latest + 1);
    assert_eq!(evicted_through(&behind), latest - 2);
}

#[tokio::test]
async fn the_history_is_also_bounded_by_the_age_of_its_events() {
    let fixture =
        TwoNetworks::with_retention("bound-age", Retention::new(50_000, 60).unwrap()).await;

    let behind = fixture.behind_the_store();
    assert_eq!(retained(&behind).len(), 6);

    // Two minutes later, everything the fixture wrote is outside a
    // one-minute window -- and the count bound, which has room for
    // fifty thousand, is not what removes it.
    fixture.clock.advance(120);
    let written = fixture
        .store
        .create_network(&OPERATOR, "gamma")
        .await
        .unwrap();

    let kept = retained(&behind);
    assert_eq!(kept, vec![i64::try_from(written.sequence()).unwrap()]);
    assert_eq!(
        evicted_through(&behind),
        i64::try_from(written.sequence()).unwrap() - 1
    );

    // The write that did the evicting is still resumable from, which
    // it has to be: its position is what the caller was just handed.
    let view = fixture.store.read().await.unwrap();
    assert!(matches!(
        view.history_everywhere(&written).await.unwrap(),
        History::Resumed { .. }
    ));
}

#[tokio::test]
async fn a_refused_write_evicts_nothing() {
    let fixture =
        TwoNetworks::with_retention("bound-atomic", Retention::new(3, A_YEAR).unwrap()).await;

    let behind = fixture.behind_the_store();
    let kept = retained(&behind);
    let mark = evicted_through(&behind);

    // A write this tight a bound would certainly evict for, refused
    // after its event was appended. The truncation is in the write's
    // own transaction, so it goes back with it: a store that
    // truncated outside the write would have moved the mark for a
    // change that never happened, and told a consumer afterwards that
    // it could not resume from a position whose events are all still
    // there.
    let refusal = fixture
        .store
        .create_network(&OPERATOR, ALPHA)
        .await
        .unwrap_err();
    assert!(matches!(refusal, Error::Conflict { .. }));

    assert_eq!(retained(&behind), kept);
    assert_eq!(evicted_through(&behind), mark);
}

#[tokio::test]
async fn the_digest_changes_in_its_own_network_and_not_in_the_other() {
    let fixture = TwoNetworks::new("digest").await;
    let reserved = selector(SelectorKind::Mac, SHARED_MAC);

    let view = fixture.store.read().await.unwrap();
    let alpha_before = view.digest(ALPHA).await.unwrap();
    let beta_before = view.digest(BETA).await.unwrap();
    let position_before = view.cursor().clone();
    drop(view);

    // A binding configured in one network.
    let written = fixture
        .store
        .create_binding(&OPERATOR, BETA, &reserved, in_pool(50), None)
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    assert_ne!(view.digest(BETA).await.unwrap(), beta_before);

    // And the assertion the digest exists for. The store's position
    // moved, so a digest derived from it -- or from anything global
    // -- would have moved here too, and every consumer mirroring
    // every other network would resync for a change that cannot
    // affect it.
    assert!(written.sequence() > position_before.sequence());
    assert_eq!(view.digest(ALPHA).await.unwrap(), alpha_before);
    drop(view);

    // The other way round, so that neither network is the one that
    // happens to work.
    let in_alpha = fixture
        .store
        .create_binding(&OPERATOR, ALPHA, &reserved, in_pool(50), None)
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    let alpha_now = view.digest(ALPHA).await.unwrap();
    let beta_now = view.digest(BETA).await.unwrap();
    assert_ne!(alpha_now, alpha_before);

    // A configuration taken back to where it was reads as where it
    // was, which is what a consumer comparing one value against the
    // one it remembers needs: removing the binding leaves the
    // network's configured set exactly as it was before it existed.
    fixture
        .store
        .delete_binding(&OPERATOR, ALPHA, &reserved, &in_alpha)
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    assert_eq!(view.digest(ALPHA).await.unwrap(), alpha_before);
    assert_eq!(view.digest(BETA).await.unwrap(), beta_now);
}

#[tokio::test]
async fn the_digest_does_not_move_when_a_lease_does() {
    let fixture = TwoNetworks::new("digest-leases").await;

    let view = fixture.store.read().await.unwrap();
    let before = view.digest(ALPHA).await.unwrap();
    drop(view);

    let lease = take(&fixture, ALPHA, &client(MAC_ONE), in_pool(50), DAY).await;

    // A digest answers "do we still agree about the configuration".
    // A lease is not configuration -- it changes whenever a client
    // appears -- so a digest that followed leases would change
    // constantly and would answer "has anything happened", which is
    // what the watch stream is for.
    let view = fixture.store.read().await.unwrap();
    assert_eq!(view.digest(ALPHA).await.unwrap(), before);

    // The lease is in the snapshot all the same, so the digest's
    // silence about it is a choice rather than a resource the store
    // forgot.
    let snapshot = view.snapshot(ALPHA).await.unwrap();
    assert_eq!(
        occurrences(&snapshot.events, ALPHA, &in_pool(50).to_string()),
        1
    );
    drop(view);

    fixture
        .store
        .revoke_lease(&OPERATOR, ALPHA, in_pool(50), &lease.cursor)
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    assert_eq!(view.digest(ALPHA).await.unwrap(), before);
}

#[tokio::test]
async fn a_network_the_store_does_not_hold_has_no_snapshot_and_no_digest() {
    let fixture = TwoNetworks::new("absent-network").await;
    let view = fixture.store.read().await.unwrap();

    // Not an empty snapshot and not a digest of nothing. A consumer's
    // next act on a complete snapshot is to delete whatever the store
    // did not mention, so "there is no such network" and "this
    // network is configured with nothing" must not share an answer.
    assert!(matches!(
        view.snapshot("gamma").await.unwrap_err(),
        Error::UnknownNetwork { .. }
    ));
    assert!(matches!(
        view.digest("gamma").await.unwrap_err(),
        Error::UnknownNetwork { .. }
    ));

    // And the two networks that do exist are unaffected by having
    // been asked about one that does not.
    assert!(view.snapshot(ALPHA).await.is_ok());
    assert!(view.digest(BETA).await.is_ok());
}

// ---------------------------------------------------------------------
// Write attribution.
//
// Every write names the actor that made it, and the store stamps that
// on the event and on the row in the same statements. Both halves are
// checked here, and the second one is checked after the first has been
// evicted -- which is the whole reason the row carries it too.
// ---------------------------------------------------------------------

/// The actor recorded against the event at a position.
fn actor_at(connection: &Connection, at: &Cursor) -> String {
    connection
        .query_row(
            "SELECT actor FROM event_log WHERE seq = ?1",
            rusqlite::params![i64::try_from(at.sequence()).unwrap()],
            |row| row.get(0),
        )
        .unwrap_or_else(|error| panic!("an event at {at}: {error}"))
}

/// Who the store says last wrote the one row `query` selects.
///
/// Every resource table carries the column, so one helper reads all
/// five: the question is the same whichever row is asked about, and
/// only the query differs.
fn written_by(connection: &Connection, query: &str, params: &[&dyn rusqlite::ToSql]) -> String {
    connection
        .query_row(query, params, |row| row.get(0))
        .unwrap_or_else(|error| panic!("a row for {query}: {error}"))
}

/// Who the store says last wrote a network's binding for a selector.
fn binding_written_by(connection: &Connection, network: &str, value: &str) -> String {
    written_by(
        connection,
        "SELECT written_by FROM binding WHERE network = ?1 AND selector_value = ?2",
        &[&network, &value],
    )
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one call per mutating method, by construction: the \
              assertion is that *every* write records its actor, so \
              the length is the method count and a method missing \
              from it is the failure this test exists to prevent. \
              Split across functions, nothing would say which \
              methods were covered."
)]
async fn every_write_records_the_actor_that_made_it() {
    // All seventeen mutating methods, each called with an actor of a
    // kind that would be plausible for it -- a consumer's token, the
    // owning peer, the daemon's own sweeper -- and every one of them
    // checked against the event it left. Every one of those
    // signatures carries the actor, and a method that took the
    // parameter and then dropped it on the floor would still compile;
    // this is what notices.
    let fixture = TwoNetworks::new("attribution").await;
    let token = Actor::Token(TokenId::for_test("f00dcafe"));
    let other = Actor::Token(TokenId::for_test("0b57ac1e"));
    let peer = Actor::Peer(1000);
    let daemon = Actor::Daemon("sweeper");

    const GAMMA: &str = "gamma";
    const GAMMA_NAMESPACE: &str = "ns-gamma";
    const SECOND_POOL: &str = "pool-two";

    let store = &fixture.store;
    let mut expected: Vec<(Cursor, &Actor)> = Vec::new();

    let created = store.create_network(&token, GAMMA).await.unwrap();
    expected.push((created.clone(), &token));

    let range = store
        .create_address_range(&token, GAMMA, SECOND_POOL, in_pool(150), in_pool(160))
        .await
        .unwrap();
    expected.push((range.clone(), &token));

    let attached = store
        .attach_interface(&token, GAMMA, GAMMA_NAMESPACE, IFNAME)
        .await
        .unwrap();
    expected.push((attached.clone(), &token));

    // The row carries the actor as well as the event, which is the
    // half that survives the event's eviction. Read here, where the
    // three rows still exist, rather than at the end of a walk that
    // removes them again.
    let connection = fixture.behind_the_store();
    assert_eq!(
        written_by(
            &connection,
            "SELECT written_by FROM network WHERE name = ?1",
            &[&GAMMA]
        ),
        token.as_recorded()
    );
    assert_eq!(
        written_by(
            &connection,
            "SELECT written_by FROM attachment WHERE namespace = ?1 AND ifname = ?2",
            &[&GAMMA_NAMESPACE, &IFNAME]
        ),
        token.as_recorded()
    );
    assert_eq!(
        written_by(
            &connection,
            "SELECT written_by FROM address_range WHERE network = ?1 AND name = ?2",
            &[&GAMMA, &SECOND_POOL]
        ),
        token.as_recorded()
    );

    let resized = store
        .update_address_range(
            &peer,
            GAMMA,
            SECOND_POOL,
            &range,
            in_pool(150),
            in_pool(170),
        )
        .await
        .unwrap();
    expected.push((resized.clone(), &peer));

    // A change restamps the row, so it names whoever produced the
    // state it is in now rather than whoever created it.
    assert_eq!(
        written_by(
            &connection,
            "SELECT written_by FROM address_range WHERE network = ?1 AND name = ?2",
            &[&GAMMA, &SECOND_POOL]
        ),
        peer.as_recorded()
    );

    let configured = store
        .update_network(&peer, GAMMA, &created, 7_200, false)
        .await
        .unwrap();
    expected.push((configured.clone(), &peer));

    // The same restamping on the one resource whose name is also the
    // network it belongs to, which is the row a write attributed to
    // the wrong scope would land on.
    assert_eq!(
        written_by(
            &connection,
            "SELECT written_by FROM network WHERE name = ?1",
            &[&GAMMA]
        ),
        peer.as_recorded()
    );

    // The binding writes happen in both networks, against the same
    // hardware address, because that is the pair of rows a store with
    // a cross-network defect would attribute to one writer.
    let shared = selector(SelectorKind::Mac, SHARED_MAC);
    let bound_alpha = store
        .create_binding(&token, ALPHA, &shared, in_pool(20), None)
        .await
        .unwrap();
    expected.push((bound_alpha.clone(), &token));

    let bound_beta = store
        .create_binding(&other, BETA, &shared, in_pool(20), None)
        .await
        .unwrap();
    expected.push((bound_beta.clone(), &other));

    let changed = store
        .update_binding(&peer, ALPHA, &shared, &bound_alpha, in_pool(21), None)
        .await
        .unwrap();
    expected.push((changed.clone(), &peer));

    // Both networks' rows, each naming its own writer: the same
    // hardware address in two networks is two unrelated clients, and
    // a store that stamped whichever actor it saw last would pass a
    // single-network version of this.
    assert_eq!(
        binding_written_by(&connection, ALPHA, SHARED_MAC),
        peer.as_recorded(),
        "a change restamps the row, so the change and not the create is what it names"
    );
    assert_eq!(
        binding_written_by(&connection, BETA, SHARED_MAC),
        other.as_recorded()
    );

    let unbound = store
        .delete_binding(&token, ALPHA, &shared, &changed)
        .await
        .unwrap();
    expected.push((unbound.clone(), &token));

    // The lease writes are the daemon's own: nothing in this phase
    // has a request behind them, and a sweep never will.
    let holder = client(MAC_ONE);
    let (taken, _) = store
        .acquire_lease(&daemon, ALPHA, &holder, in_pool(30), DAY, None)
        .await
        .unwrap();
    expected.push((taken.clone(), &daemon));

    let renewed = store
        .renew_lease(&daemon, ALPHA, in_pool(30), &holder, DAY, None)
        .await
        .unwrap();
    expected.push((renewed.clone(), &daemon));

    assert_eq!(
        written_by(
            &connection,
            "SELECT written_by FROM lease WHERE network = ?1 AND address = ?2",
            &[&ALPHA, &u32::from(in_pool(30))]
        ),
        daemon.as_recorded()
    );
    let revoked = store
        .revoke_lease(&peer, ALPHA, in_pool(30), &renewed)
        .await
        .unwrap();
    expected.push((revoked.clone(), &peer));

    let (allocated, lease) = store
        .allocate_lease(&daemon, BETA, &holder, None, DAY, None)
        .await
        .unwrap();
    expected.push((allocated.clone(), &daemon));

    // Two writes in one transaction, so the position returned is the
    // later of them and the revocation it rolled over is the earlier.
    let over_the_lease = store
        .create_binding_revoking_lease(
            &peer,
            BETA,
            &selector(SelectorKind::Mac, MAC_TWO),
            lease.address,
            None,
            &lease.lease_id,
        )
        .await
        .unwrap();
    expected.push((over_the_lease.clone(), &peer));

    let (lapsing, _) = store
        .acquire_lease(&daemon, ALPHA, &holder, in_pool(40), 60, None)
        .await
        .unwrap();
    expected.push((lapsing.clone(), &daemon));

    fixture.clock.advance(120);
    let (swept, gone) = store.sweep_expired_leases(&daemon, ALPHA).await.unwrap();
    assert_eq!(gone.len(), 1);
    expected.push((swept.expect("the sweep wrote an event").clone(), &daemon));

    let detached = store
        .detach_interface(&peer, GAMMA, GAMMA_NAMESPACE, IFNAME, &attached)
        .await
        .unwrap();
    expected.push((detached.clone(), &peer));

    let range_gone = store
        .delete_address_range(&peer, GAMMA, SECOND_POOL, &resized)
        .await
        .unwrap();
    expected.push((range_gone.clone(), &peer));

    let network_gone = store
        .delete_network(&token, GAMMA, &configured)
        .await
        .unwrap();
    expected.push((network_gone.clone(), &token));

    for (at, actor) in &expected {
        assert_eq!(
            &actor_at(&connection, at),
            &actor.as_recorded(),
            "the event at {at} should name the actor that wrote it"
        );
    }

    // Nineteen calls over the seventeen methods -- two of them twice,
    // once per network -- so a method missed from the walk above
    // fails here rather than silently going unchecked.
    assert_eq!(expected.len(), 19);

    // And nothing anywhere in the log is unattributed, which covers
    // the fixture's own writes as well as this test's.
    let unattributed: i64 = connection
        .query_row(
            "SELECT count(*) FROM event_log WHERE actor = 'unrecorded'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(unattributed, 0);

    assert_eq!(store.cross_network_answers(), 0);
}

#[tokio::test]
async fn an_actor_survives_on_the_resource_after_its_event_has_been_evicted() {
    // Two events of history, so the bindings written below are pushed
    // out of the window by the writes that follow them. This is the
    // question the row's own column exists to answer: the log is
    // bounded and the resource is not, so "who configured the answer
    // this network is giving now" outlives the event that said so.
    let fixture =
        TwoNetworks::with_retention("attribution-evicted", Retention::new(2, A_YEAR).unwrap())
            .await;
    let token = Actor::Token(TokenId::for_test("f00dcafe"));
    let peer = Actor::Peer(1000);

    let shared = selector(SelectorKind::Mac, SHARED_MAC);
    let alpha = fixture
        .store
        .create_binding(&token, ALPHA, &shared, in_pool(20), None)
        .await
        .unwrap();
    let beta = fixture
        .store
        .create_binding(&peer, BETA, &shared, in_pool(20), None)
        .await
        .unwrap();

    // Three more writes, which puts both of the positions above
    // outside a two-event window.
    for last_octet in [31, 32, 33] {
        fixture
            .store
            .create_binding(
                &peer,
                ALPHA,
                &selector(SelectorKind::Mac, &format!("52:54:00:00:00:{last_octet}")),
                in_pool(last_octet),
                None,
            )
            .await
            .unwrap();
    }

    let view = fixture.store.read().await.unwrap();
    for at in [&alpha, &beta] {
        assert!(matches!(
            view.history(ALPHA, at).await.unwrap(),
            History::Evicted { .. }
        ));
    }
    drop(view);

    let connection = fixture.behind_the_store();
    for at in [&alpha, &beta] {
        let surviving: i64 = connection
            .query_row(
                "SELECT count(*) FROM event_log WHERE seq = ?1",
                rusqlite::params![i64::try_from(at.sequence()).unwrap()],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(surviving, 0, "the event at {at} should have been evicted");
    }

    // The same address in both networks, each row still naming its
    // own writer. One network would have proved nothing: a store that
    // stamped whichever actor it saw last would pass that test.
    assert_eq!(
        binding_written_by(&connection, ALPHA, SHARED_MAC),
        token.as_recorded()
    );
    assert_eq!(
        binding_written_by(&connection, BETA, SHARED_MAC),
        peer.as_recorded()
    );
}

// ---------------------------------------------------------------------
// Tokens.
//
// A token is not a resource of a network and its mutations are not
// events, so these tests ask different questions from the ones above:
// what is stored of a secret, what a token may reach, and what it may
// hand on. The last of those is the one worth the most, because a
// token that can mint a wider token is the whole boundary gone.
// ---------------------------------------------------------------------

/// The uid the daemon runs as, for a test that mints as the peer.
const OWNER: u32 = 1000;

/// Mint a token as the owning peer, which may mint anything.
async fn mint_as_owner(
    fixture: &TwoNetworks,
    name: &str,
    scope: TokenScope,
    capabilities: &[Capability],
) -> MintedToken {
    fixture
        .store
        .mint(&Caller::OwningPeer(OWNER), name, &scope, capabilities)
        .await
        .expect("a token minted by the owning peer")
}

/// What the table holds for a token's secret.
fn stored_hash(connection: &Connection, id: &TokenId) -> String {
    connection
        .query_row(
            "SELECT secret_sha256 FROM token WHERE id = ?1",
            rusqlite::params![id.as_str()],
            |row| row.get(0),
        )
        .unwrap()
}

#[tokio::test]
async fn a_minted_secret_verifies_and_the_table_holds_only_its_hash() {
    let fixture = TwoNetworks::new("token-secret").await;

    let minted = mint_as_owner(
        &fixture,
        "the home ipam",
        TokenScope::Networks(vec![ALPHA.to_owned()]),
        &[Capability::Read, Capability::Watch],
    )
    .await;

    // The secret is the engine's randomness, as hex, and it is the
    // only thing here that was never stored.
    assert_eq!(minted.secret.len(), 64);
    let stored = stored_hash(&fixture.behind_the_store(), &minted.token.id);
    assert_ne!(stored, minted.secret);
    assert_eq!(stored.len(), 64);

    // Nothing in the row is the secret. Checked across the whole row
    // rather than against the one column it would be in, because the
    // failure being guarded against is a secret written somewhere
    // nobody meant to write one.
    let row: String = fixture
        .behind_the_store()
        .query_row(
            "SELECT coalesce(group_concat(value, ' '), '') FROM token, json_each(
                 json_array(token.id, name, secret_sha256, minted_by)
             ) WHERE token.id = ?1",
            rusqlite::params![minted.token.id.as_str()],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!row.contains(&minted.secret), "{row}");

    // And presenting it answers with the token it was minted for.
    let verified = fixture
        .store
        .authenticate(&minted.secret)
        .await
        .unwrap()
        .expect("the secret should verify");
    assert_eq!(verified.id, minted.token.id);
    assert_eq!(
        verified.capabilities,
        vec![Capability::Read, Capability::Watch]
    );
    assert_eq!(verified.minted_by, Actor::Peer(OWNER).as_recorded());

    // A secret nothing was minted with is no answer rather than an
    // error, so no message bound for a log ever has to name it.
    assert!(
        fixture
            .store
            .authenticate(&"0".repeat(64))
            .await
            .unwrap()
            .is_none()
    );

    // The last use is recorded by the verification itself, so a
    // dormant credential is visible in a listing.
    assert_eq!(minted.token.last_used_at, None);
    let listed = fixture
        .store
        .list(&Caller::OwningPeer(OWNER))
        .await
        .unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].last_used_at, Some(FIXTURE_NOW));
}

#[tokio::test]
async fn a_token_reaches_only_the_networks_its_scope_names() {
    // Two networks holding the same address, which is why the scope
    // is a set of names and not anything derived from what a network
    // contains.
    let fixture = TwoNetworks::new("token-scope").await;

    let narrow = mint_as_owner(
        &fixture,
        "alpha only",
        TokenScope::Networks(vec![ALPHA.to_owned()]),
        &[Capability::Read],
    )
    .await;
    let wide = mint_as_owner(
        &fixture,
        "everywhere",
        TokenScope::EveryNetwork,
        &[Capability::Read],
    )
    .await;

    let narrow = fixture
        .store
        .authenticate(&narrow.secret)
        .await
        .unwrap()
        .expect("the narrow token");
    assert!(narrow.may_reach(ALPHA));
    assert!(!narrow.may_reach(BETA));

    // Not the other network's name, and not a name that merely looks
    // like its own: the comparison is the whole name.
    assert!(!narrow.may_reach("alpha-two"));
    assert!(!narrow.may_reach("gamma"));

    let wide = fixture
        .store
        .authenticate(&wide.secret)
        .await
        .unwrap()
        .expect("the wide token");
    assert!(wide.may_reach(ALPHA));
    assert!(wide.may_reach(BETA));

    // Including a network that did not exist when it was minted,
    // which is what the every-network form means and why it is a
    // variant rather than a list the store filled in at minting.
    fixture
        .store
        .create_network(&OPERATOR, "gamma")
        .await
        .unwrap();
    assert!(wide.may_reach("gamma"));
}

#[tokio::test]
async fn a_token_cannot_mint_a_scope_its_minter_does_not_hold() {
    let fixture = TwoNetworks::new("token-subset-scope").await;

    let admin = mint_as_owner(
        &fixture,
        "alpha's operator",
        TokenScope::Networks(vec![ALPHA.to_owned()]),
        &[Capability::Read, Capability::Write, Capability::Admin],
    )
    .await;
    let minter = Caller::Token(admin.token.id.clone());

    // The every-network form, which is the one that matters: a token
    // holding admin in one network minting itself the whole store is
    // the boundary defeated in a single call.
    let refusal = fixture
        .store
        .mint(
            &minter,
            "everything",
            &TokenScope::EveryNetwork,
            &[Capability::Read],
        )
        .await
        .unwrap_err();
    match &refusal {
        Error::Unauthorised { detail, .. } => assert!(detail.contains("every network"), "{detail}"),
        other => panic!("expected the mint to be refused, got {other:?}"),
    }

    // And the other network by name, which is the same rule reached
    // the other way round.
    assert!(matches!(
        fixture
            .store
            .mint(
                &minter,
                "the other network",
                &TokenScope::Networks(vec![BETA.to_owned()]),
                &[Capability::Read],
            )
            .await,
        Err(Error::Unauthorised { .. })
    ));

    // Its own network is allowed, which is what makes the two
    // refusals above about the scope rather than about minting.
    let narrowed = fixture
        .store
        .mint(
            &minter,
            "alpha's reader",
            &TokenScope::Networks(vec![ALPHA.to_owned()]),
            &[Capability::Read],
        )
        .await
        .unwrap();
    assert_eq!(
        narrowed.token.minted_by,
        format!("token:{}", admin.token.id)
    );

    // Nothing was written for the refused mints: the store holds the
    // two tokens it accepted and no more.
    assert_eq!(
        fixture
            .store
            .list(&Caller::OwningPeer(OWNER))
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn a_token_cannot_mint_a_capability_it_does_not_hold() {
    let fixture = TwoNetworks::new("token-subset-capability").await;

    let admin = mint_as_owner(
        &fixture,
        "a reader who may mint",
        TokenScope::Networks(vec![ALPHA.to_owned()]),
        &[Capability::Read, Capability::Admin],
    )
    .await;
    let minter = Caller::Token(admin.token.id);

    for withheld in [Capability::Write, Capability::Watch] {
        let refusal = fixture
            .store
            .mint(
                &minter,
                "a wider token",
                &TokenScope::Networks(vec![ALPHA.to_owned()]),
                &[Capability::Read, withheld],
            )
            .await
            .unwrap_err();

        match &refusal {
            Error::Unauthorised { detail, .. } => {
                assert!(detail.contains(withheld.as_str()), "{detail}");
            }
            other => panic!("expected the mint to be refused, got {other:?}"),
        }
    }

    // What it does hold, it may hand on -- including the admin
    // capability itself, which is how an operator delegates.
    assert!(
        fixture
            .store
            .mint(
                &minter,
                "another operator",
                &TokenScope::Networks(vec![ALPHA.to_owned()]),
                &[Capability::Read, Capability::Admin],
            )
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn a_token_without_the_admin_capability_cannot_mint_at_all() {
    // The subset rule alone would let a read-only token mint
    // read-only tokens, which widens nothing and multiplies
    // credentials nobody issued. Minting needs the capability, and
    // the store is where that is decided rather than only in whatever
    // serves the socket.
    let fixture = TwoNetworks::new("token-mint-needs-admin").await;

    let reader = mint_as_owner(
        &fixture,
        "a reader",
        TokenScope::EveryNetwork,
        &[Capability::Read, Capability::Watch],
    )
    .await;

    let refusal = fixture
        .store
        .mint(
            &Caller::Token(reader.token.id),
            "another reader",
            &TokenScope::EveryNetwork,
            &[Capability::Read],
        )
        .await
        .unwrap_err();

    match &refusal {
        Error::Unauthorised { detail, .. } => assert!(detail.contains("admin"), "{detail}"),
        other => panic!("expected the mint to be refused, got {other:?}"),
    }
}

#[tokio::test]
async fn a_removed_token_stops_authenticating_and_still_names_its_writes() {
    let fixture = TwoNetworks::new("token-removed").await;

    let minted = mint_as_owner(
        &fixture,
        "a consumer",
        TokenScope::Networks(vec![ALPHA.to_owned(), BETA.to_owned()]),
        &[Capability::Write],
    )
    .await;
    let actor = Actor::Token(minted.token.id.clone());

    let shared = selector(SelectorKind::Mac, SHARED_MAC);
    fixture
        .store
        .create_binding(&actor, ALPHA, &shared, in_pool(20), None)
        .await
        .unwrap();

    fixture
        .store
        .delete(&Caller::OwningPeer(OWNER), &minted.token.id)
        .await
        .unwrap();

    assert!(
        fixture
            .store
            .authenticate(&minted.secret)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        fixture
            .store
            .list(&Caller::OwningPeer(OWNER))
            .await
            .unwrap()
            .is_empty()
    );

    // A token the store does not have is reported as absent rather
    // than quietly succeeding, because a caller that believes it has
    // revoked a credential and has not is the worst outcome here.
    assert!(matches!(
        fixture
            .store
            .delete(&Caller::OwningPeer(OWNER), &minted.token.id)
            .await,
        Err(Error::NotFound { .. })
    ));

    // The attribution outlives the credential. "Who configured this
    // binding" is a question about the past, and a token revoked this
    // morning is still its answer.
    let connection = fixture.behind_the_store();
    assert_eq!(
        binding_written_by(&connection, ALPHA, SHARED_MAC),
        actor.as_recorded()
    );

    // The scope and the capabilities went with it, so there is no
    // half-removed token for a later mint to compare against.
    let orphans: i64 = connection
        .query_row(
            "SELECT (SELECT count(*) FROM token_network)
                  + (SELECT count(*) FROM token_capability)",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(orphans, 0);
}

#[tokio::test]
async fn minting_a_token_leaves_no_event_in_any_networks_history() {
    // The claim the token design rests on, asserted rather than
    // described: a token has no network to log an event against,
    // so it logs none, and the store's order does not move for it.
    let fixture = TwoNetworks::new("token-no-event").await;

    let view = fixture.store.read().await.unwrap();
    let before = view.cursor().clone();
    drop(view);

    let minted = mint_as_owner(
        &fixture,
        "a consumer",
        TokenScope::EveryNetwork,
        &[Capability::Read],
    )
    .await;
    fixture.store.authenticate(&minted.secret).await.unwrap();
    fixture
        .store
        .delete(&Caller::OwningPeer(OWNER), &minted.token.id)
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    assert_eq!(view.cursor(), &before);
    for network in [ALPHA, BETA] {
        let (events, _) = resumed(view.history(network, &before).await.unwrap());
        assert!(events.is_empty(), "{events:?}");
    }
}

#[tokio::test]
async fn a_token_that_could_do_nothing_is_refused() {
    // Both of these are a mistake rather than a configuration, and
    // the typed form for what the caller meant is right there: the
    // every-network scope, or a capability.
    let fixture = TwoNetworks::new("token-useless").await;

    assert!(matches!(
        fixture
            .store
            .mint(
                &Caller::OwningPeer(OWNER),
                "reaches nothing",
                &TokenScope::Networks(Vec::new()),
                &[Capability::Read],
            )
            .await,
        Err(Error::Invalid { .. })
    ));

    assert!(matches!(
        fixture
            .store
            .mint(
                &Caller::OwningPeer(OWNER),
                "does nothing",
                &TokenScope::EveryNetwork,
                &[],
            )
            .await,
        Err(Error::Invalid { .. })
    ));

    assert!(
        fixture
            .store
            .list(&Caller::OwningPeer(OWNER))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn a_deletion_names_the_actor_that_removed_it() {
    // The one event whose state cannot carry the answer. A deletion's
    // state is the absence it reports, so the event's own column is
    // the only place the remover can be named -- and "who deleted
    // this binding" is the question attribution is for.
    let fixture = TwoNetworks::new("attribution-deletion").await;
    let token = Actor::Token(TokenId::for_test("f00dcafe"));
    let peer = Actor::Peer(1000);

    let shared = selector(SelectorKind::Mac, SHARED_MAC);
    let before = start(&fixture);
    let created = fixture
        .store
        .create_binding(&token, ALPHA, &shared, in_pool(20), None)
        .await
        .unwrap();
    let removed = fixture
        .store
        .delete_binding(&peer, ALPHA, &shared, &created)
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    let (events, _) = resumed(view.history(ALPHA, &before).await.unwrap());

    let deletion = events
        .iter()
        .find(|event| event.cursor == removed)
        .expect("the deletion's event");
    assert_eq!(deletion.state, None);
    assert_eq!(deletion.actor, peer.as_recorded());

    // And the write it undid still names whoever made that, so the
    // history reads as two acts by two parties rather than one.
    let creation = events
        .iter()
        .find(|event| event.cursor == created)
        .expect("the creation's event");
    assert_eq!(creation.actor, token.as_recorded());
}

#[tokio::test]
async fn a_read_of_a_resource_names_who_last_wrote_it() {
    // All five kinds, read through the interface rather than out of
    // the database, and in both networks: an answer that named one
    // network's writer for the other's row is the project's central
    // failure mode wearing a new field.
    let fixture = TwoNetworks::new("attribution-reads").await;
    let token = Actor::Token(TokenId::for_test("f00dcafe"));
    let other = Actor::Token(TokenId::for_test("0b57ac1e"));

    let shared = selector(SelectorKind::Mac, SHARED_MAC);
    let holder = client(MAC_ONE);
    for (network, actor) in [(ALPHA, &token), (BETA, &other)] {
        fixture
            .store
            .create_binding(actor, network, &shared, in_pool(20), None)
            .await
            .unwrap();
        fixture
            .store
            .acquire_lease(actor, network, &holder, in_pool(30), DAY, None)
            .await
            .unwrap();
    }

    let view = fixture.store.read().await.unwrap();

    // The fixture built the networks, their interfaces and their
    // pools as the operator, and every one of those reads says so.
    for network in [ALPHA, BETA] {
        assert_eq!(
            view.network(network).await.unwrap().unwrap().written_by,
            OPERATOR.as_recorded()
        );
        assert_eq!(
            view.address_range(network, POOL)
                .await
                .unwrap()
                .unwrap()
                .written_by,
            OPERATOR.as_recorded()
        );
    }
    for network in view.networks().await.unwrap() {
        assert_eq!(network.written_by, OPERATOR.as_recorded());
    }
    assert_eq!(
        view.attachment(ALPHA, ALPHA_NAMESPACE, IFNAME)
            .await
            .unwrap()
            .unwrap()
            .written_by,
        OPERATOR.as_recorded()
    );
    assert_eq!(
        fixture
            .store
            .interface_owner(BETA_NAMESPACE, IFNAME)
            .await
            .unwrap()
            .unwrap()
            .written_by,
        OPERATOR.as_recorded()
    );

    // The bindings and the leases were written by a different party
    // in each network, over the same address, and each answer names
    // its own.
    for (network, actor) in [(ALPHA, &token), (BETA, &other)] {
        assert_eq!(
            view.binding(network, &shared)
                .await
                .unwrap()
                .unwrap()
                .written_by,
            actor.as_recorded()
        );
        assert_eq!(
            view.lookup_binding(network, &presenting(SelectorKind::Mac, SHARED_MAC))
                .await
                .unwrap()
                .unwrap()
                .written_by,
            actor.as_recorded()
        );
        assert_eq!(
            view.lease(network, in_pool(30))
                .await
                .unwrap()
                .unwrap()
                .written_by,
            actor.as_recorded()
        );

        let bindings = view.bindings(network).await.unwrap();
        assert!(bindings.iter().all(|b| b.written_by == actor.as_recorded()));
        let held = view.leases_held_by(network, &holder).await.unwrap();
        assert!(held.iter().all(|l| l.written_by == actor.as_recorded()));
    }

    assert_eq!(fixture.store.cross_network_answers(), 0);
}

#[tokio::test]
async fn a_resources_state_and_its_struct_agree_on_who_wrote_it() {
    // The state a consumer applies and the struct a reader gets are
    // built by two statements in two modules. A consumer that applied
    // the first and then read the second would hold two answers to
    // one question, so the two spellings are compared rather than
    // kept in step by hand.
    let fixture = TwoNetworks::new("attribution-state").await;
    let token = Actor::Token(TokenId::for_test("f00dcafe"));

    configure(
        &fixture,
        ALPHA,
        &selector(SelectorKind::Mac, SHARED_MAC),
        in_pool(60),
    )
    .await;
    fixture
        .store
        .acquire_lease(&token, ALPHA, &client(MAC_ONE), in_pool(50), DAY, None)
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    let snapshot = view.snapshot(ALPHA).await.unwrap();

    // Every kind the store writes, so a state that forgot the key is
    // a failure here rather than a gap nobody notices.
    assert_eq!(snapshot.events.len(), 5);
    for event in &snapshot.events {
        let state = event.state.as_deref().expect("a snapshot states what is");
        assert!(
            state.contains(&format!(r#""written_by":"{}""#, event.actor)),
            "{:?}: {state}",
            event.kind
        );
    }

    // And the one written by somebody other than the fixture's
    // operator, so the assertion above is not satisfied by every
    // state carrying one value.
    let lease = view.lease(ALPHA, in_pool(50)).await.unwrap().unwrap();
    assert_eq!(lease.written_by, token.as_recorded());
    assert_ne!(lease.written_by, OPERATOR.as_recorded());
}

#[tokio::test]
async fn a_token_cannot_remove_a_token_outside_its_scope() {
    // Removing a credential breaks whatever was using it, so this is
    // the same boundary a mint has to respect, reached from the other
    // side. Two networks, because a store that compared nothing would
    // pass a test with one.
    let fixture = TwoNetworks::new("token-remove-scope").await;

    let alpha_admin = mint_as_owner(
        &fixture,
        "alpha's operator",
        TokenScope::Networks(vec![ALPHA.to_owned()]),
        &[Capability::Read, Capability::Admin],
    )
    .await;
    let beta_consumer = mint_as_owner(
        &fixture,
        "beta's consumer",
        TokenScope::Networks(vec![BETA.to_owned()]),
        &[Capability::Read],
    )
    .await;
    let alpha_consumer = mint_as_owner(
        &fixture,
        "alpha's consumer",
        TokenScope::Networks(vec![ALPHA.to_owned()]),
        &[Capability::Read],
    )
    .await;
    let everywhere = mint_as_owner(
        &fixture,
        "a reader of everything",
        TokenScope::EveryNetwork,
        &[Capability::Read],
    )
    .await;

    let caller = Caller::Token(alpha_admin.token.id.clone());

    // The other network's consumer, and a token that reaches every
    // network: neither is this caller's to take away.
    for outside in [&beta_consumer, &everywhere] {
        assert!(matches!(
            fixture.store.delete(&caller, &outside.token.id).await,
            Err(Error::Unauthorised { .. })
        ));
        assert!(
            fixture
                .store
                .authenticate(&outside.secret)
                .await
                .unwrap()
                .is_some(),
            "a refused removal must leave the credential working"
        );
    }

    // Its own network's consumer is, which is what makes the refusals
    // above about the scope rather than about removing.
    fixture
        .store
        .delete(&caller, &alpha_consumer.token.id)
        .await
        .unwrap();
    assert!(
        fixture
            .store
            .authenticate(&alpha_consumer.secret)
            .await
            .unwrap()
            .is_none()
    );

    // A token without admin cannot remove even inside its own scope.
    assert!(matches!(
        fixture
            .store
            .delete(&Caller::Token(beta_consumer.token.id), &everywhere.token.id)
            .await,
        Err(Error::Unauthorised { .. })
    ));
}

#[tokio::test]
async fn a_listing_shows_only_the_tokens_the_caller_can_reach() {
    // A network's name is its identifier, so a listing that showed a
    // token scoped to a network the caller may not reach would say
    // that the network exists. That is the same leak as answering a
    // read outside a scope, in a shape an operator would not think to
    // look for.
    let fixture = TwoNetworks::new("token-list-scope").await;

    let alpha_admin = mint_as_owner(
        &fixture,
        "alpha's operator",
        TokenScope::Networks(vec![ALPHA.to_owned()]),
        &[Capability::Read, Capability::Admin],
    )
    .await;
    let beta_admin = mint_as_owner(
        &fixture,
        "beta's operator",
        TokenScope::Networks(vec![BETA.to_owned()]),
        &[Capability::Read, Capability::Admin],
    )
    .await;
    let everywhere = mint_as_owner(
        &fixture,
        "the whole store's operator",
        TokenScope::EveryNetwork,
        &[Capability::Read, Capability::Admin],
    )
    .await;

    let named = |tokens: Vec<crate::tokens::Token>| {
        let mut names: Vec<String> = tokens.into_iter().map(|token| token.name).collect();
        names.sort();
        names
    };

    // Each operator sees its own token and nothing of the other
    // network's, not even that it exists.
    assert_eq!(
        named(
            fixture
                .store
                .list(&Caller::Token(alpha_admin.token.id.clone()))
                .await
                .unwrap()
        ),
        vec!["alpha's operator".to_owned()]
    );
    assert_eq!(
        named(
            fixture
                .store
                .list(&Caller::Token(beta_admin.token.id))
                .await
                .unwrap()
        ),
        vec!["beta's operator".to_owned()]
    );

    // An every-network admin token sees all three, and so does the
    // owning peer, which has no scope at all.
    for caller in [
        Caller::Token(everywhere.token.id),
        Caller::OwningPeer(OWNER),
    ] {
        assert_eq!(fixture.store.list(&caller).await.unwrap().len(), 3);
    }

    // And a token that may reach a network but holds no admin is
    // refused the listing rather than given a filtered one, the
    // operations on credentials being the operator's own.
    let reader = mint_as_owner(
        &fixture,
        "alpha's reader",
        TokenScope::Networks(vec![ALPHA.to_owned()]),
        &[Capability::Read],
    )
    .await;
    assert!(matches!(
        fixture.store.list(&Caller::Token(reader.token.id)).await,
        Err(Error::Unauthorised { .. })
    ));
}

// ---------------------------------------------------------------------
// The epoch mint, the change signal, and the view count.
//
// The three things the store owes a consumer that watches it. Two of
// them are about the same hazard from opposite ends: a cursor has an
// epoch as well as a sequence, so anything that replaces the epoch
// while a write is in flight can produce a position belonging to
// neither order. The third is a number a bound is enforced against.
// ---------------------------------------------------------------------

/// Configure a binding and report the position it was written at.
///
/// `configure` above reads the binding back, which these tests do not
/// want: what they compare is positions, and a read in between would
/// open a view and move nothing but the thread count.
async fn write_binding(
    fixture: &TwoNetworks,
    network: &str,
    mac: &str,
    address: Ipv4Addr,
) -> Cursor {
    fixture
        .store
        .create_binding(
            &OPERATOR,
            network,
            &selector(SelectorKind::Mac, mac),
            address,
            None,
        )
        .await
        .expect("a binding")
}

/// The two epochs a resync names, or a failure naming what came back
/// instead.
fn epoch_changed(history: History) -> (Epoch, Epoch) {
    match history {
        History::EpochChanged { presented, store } => (presented, store),
        other => panic!("expected the epoch to be reported as changed, got {other:?}"),
    }
}

#[tokio::test]
async fn a_position_from_before_a_mint_is_told_the_epoch_changed() {
    let fixture = TwoNetworks::new("mint-resync").await;
    let before = fixture.store.epoch();

    let view = fixture.store.read().await.unwrap();
    let remembered = view.cursor().clone();
    drop(view);

    let mut changes = fixture.store.subscribe();
    let minted = fixture.store.mint_epoch(&OPERATOR).await.unwrap();

    assert_ne!(minted.epoch(), &before);
    assert_eq!(fixture.store.epoch(), *minted.epoch());

    // Every watcher is told to go and look, which is what makes a
    // mint "everybody resync" expressed as data rather than as an
    // operational instruction nobody can enforce.
    changes.changed().await.unwrap();
    assert_eq!(*changes.borrow_and_update(), minted);

    let view = fixture.store.read().await.unwrap();
    assert_eq!(view.cursor().epoch(), minted.epoch());

    // Both networks' own histories and the store-wide one all refuse
    // the remembered position, and all of them name the two epochs:
    // a consumer has to be able to say which store it thought it was
    // holding a position in, and an operator reading the refusal has
    // to be able to tell a mint from a store that went backwards.
    for network in [ALPHA, BETA] {
        let (presented, store) = epoch_changed(view.history(network, &remembered).await.unwrap());
        assert_eq!(presented, before);
        assert_eq!(&store, minted.epoch());
    }

    let (presented, store) = epoch_changed(view.history_everywhere(&remembered).await.unwrap());
    assert_eq!(presented, before);
    assert_eq!(&store, minted.epoch());

    // And what a resync does next lands in the new order: the
    // snapshot it takes carries a position the store will go on
    // issuing numbers after, in each network it asks about.
    for network in [ALPHA, BETA] {
        let snapshot = view.snapshot(network).await.unwrap();
        assert_eq!(snapshot.cursor.epoch(), minted.epoch());
    }
}

#[tokio::test]
async fn the_sequence_counter_does_not_restart_when_the_epoch_is_minted() {
    let fixture = TwoNetworks::new("mint-sequence").await;

    let last = write_binding(&fixture, ALPHA, MAC_ONE, in_pool(51)).await;
    let minted = fixture.store.mint_epoch(&OPERATOR).await.unwrap();

    // The mint says where the new order starts, and that is where the
    // old one had reached rather than the beginning.
    assert_eq!(minted.sequence(), last.sequence());

    // A write in each network afterwards, because the counter is one
    // order over both of them: a store that restarted it would be
    // reissuing numbers for events neither network can see belong to
    // the other.
    let alpha = write_binding(&fixture, ALPHA, MAC_TWO, in_pool(52)).await;
    let beta = write_binding(&fixture, BETA, MAC_TWO, in_pool(52)).await;

    assert!(
        alpha.sequence() > last.sequence(),
        "{alpha} should be after {last}, which the old order had already issued"
    );
    assert!(beta.sequence() > alpha.sequence(), "{beta} after {alpha}");
    assert_eq!(alpha.epoch(), minted.epoch());
    assert_eq!(beta.epoch(), minted.epoch());

    // Which is what keeps the two orders apart for anything that
    // compared sequence numbers and ignored epochs: no position the
    // old order issued is issued again by the new one. A second mint
    // behaves the same way, so this is the mint's property and not
    // something true only of the first one.
    let again = fixture.store.mint_epoch(&OPERATOR).await.unwrap();
    assert_eq!(again.sequence(), beta.sequence());
    assert_ne!(again.epoch(), minted.epoch());
    let after = write_binding(&fixture, BETA, MAC_THREE, in_pool(53)).await;
    assert!(after.sequence() > again.sequence(), "{after} after {again}");
}

#[tokio::test]
async fn a_write_in_flight_across_a_mint_belongs_to_one_order_or_the_other() {
    let fixture = TwoNetworks::new("mint-in-flight").await;
    let before = fixture.store.epoch();

    // A write and a mint dispatched together, so that each is queued
    // while the other is still unfinished. Writes are serialised on
    // the store's writer thread rather than at the call site, so one
    // of the two ran first and this test deliberately does not say
    // which: what it asserts is the pair that has to hold either way.
    //
    // The failure it exists to catch is a write that read the epoch
    // where it was built instead of where it ran. Such a write would
    // stamp the old order's epoch on a position the new order issued
    // -- a cursor belonging to no history at all, handed back as
    // though it belonged to this one -- and nothing downstream could
    // notice, because both halves of it look entirely plausible.
    let (written, minted) = tokio::join!(
        write_binding(&fixture, ALPHA, MAC_ONE, in_pool(61)),
        fixture.store.mint_epoch(&OPERATOR),
    );
    let minted = minted.unwrap();
    assert_ne!(minted.epoch(), &before);

    // The mint's own cursor is the boundary: it names the position
    // the new order starts at, so which side of the mint a write fell
    // on is answered by its sequence number alone.
    assert_epoch_matches_order(&written, &before, &minted);

    // The same pair the other way round, in the other network, so
    // that both orderings are exercised rather than whichever one the
    // runtime happens to produce.
    let (again, also_written) = tokio::join!(
        fixture.store.mint_epoch(&OPERATOR),
        write_binding(&fixture, BETA, MAC_ONE, in_pool(61)),
    );
    let again = again.unwrap();
    assert_ne!(again.epoch(), minted.epoch());
    assert_epoch_matches_order(&also_written, minted.epoch(), &again);

    // Read back, each cursor is answered as what it is rather than
    // quietly continued: a position in the current epoch resumes, and
    // one from an order that has been replaced is refused and names
    // both epochs. The one thing neither may be is served events
    // under numbers from somebody else's history.
    let view = fixture.store.read().await.unwrap();
    for cursor in [&written, &also_written] {
        if cursor.epoch() == view.cursor().epoch() {
            assert!(matches!(
                view.history_everywhere(cursor).await.unwrap(),
                History::Resumed { .. }
            ));
        } else {
            let (presented, reported) =
                epoch_changed(view.history_everywhere(cursor).await.unwrap());
            assert_eq!(&presented, cursor.epoch());
            assert_eq!(&reported, view.cursor().epoch());
        }
    }
}

/// Assert that a write's cursor names the epoch its sequence number
/// belongs to, given the mint it was racing.
///
/// `before` is the epoch the store had, and `minted` the mint's own
/// cursor, which is the position the new order starts at. A write at
/// or below that position was applied in the old order and a write
/// above it in the new one, so the epoch each carries is decided
/// rather than a matter of taste.
fn assert_epoch_matches_order(written: &Cursor, before: &Epoch, minted: &Cursor) {
    if written.sequence() > minted.sequence() {
        assert_eq!(
            written.epoch(),
            minted.epoch(),
            "{written} was issued after the mint at {minted} and should be in its epoch"
        );
    } else {
        assert_eq!(
            written.epoch(),
            before,
            "{written} was issued before the mint at {minted} and should be in the old epoch"
        );
    }
}

#[tokio::test]
async fn the_change_signal_moves_once_per_mutation_and_its_position_reads_at_once() {
    let fixture = TwoNetworks::new("subscribe").await;
    let mut changes = fixture.store.subscribe();

    // Nothing has moved since the receiver was taken. The fixture's
    // own writes are behind it, and a receiver that reported them
    // would be telling every new consumer to go and read before it
    // had missed anything.
    assert!(!changes.has_changed().unwrap());

    let mut reached = start(&fixture);
    for (network, address) in [(ALPHA, in_pool(71)), (BETA, in_pool(71))] {
        let written = write_binding(&fixture, network, SHARED_MAC, address).await;

        changes.changed().await.unwrap();
        let announced = changes.borrow_and_update().clone();

        // The signal carries the position the write was assigned
        // rather than something near it.
        assert_eq!(announced, written);

        // And the position is readable the instant it arrives. A
        // signal sent before its own transaction had committed would
        // send this read to a position that is not there yet, and the
        // symptom would be an intermittently empty answer rather than
        // an error -- so the read happens here, on the signal, rather
        // than after anything that might have let the commit catch
        // up.
        let view = fixture.store.read().await.unwrap();
        let (events, cursor) = resumed(view.history_everywhere(&reached).await.unwrap());
        assert!(
            events.iter().any(|event| event.cursor == announced),
            "the event at {announced} should be readable as soon as it is announced"
        );
        assert!(cursor.sequence() >= announced.sequence());
        drop(view);

        reached = announced;

        // Once per mutation: the movement above was consumed, and
        // nothing has written since.
        assert!(!changes.has_changed().unwrap());
    }

    // A read is not a movement, in either shape the store answers one
    // in. Both go through the same writer thread as a write, so a
    // signal sent for every job rather than for every mutation would
    // wake every watcher here.
    let view = fixture.store.read().await.unwrap();
    assert!(view.network(ALPHA).await.unwrap().is_some());
    assert!(view.network(BETA).await.unwrap().is_some());
    drop(view);
    assert!(
        fixture
            .store
            .interface_owner(ALPHA_NAMESPACE, IFNAME)
            .await
            .unwrap()
            .is_some()
    );
    assert!(!changes.has_changed().unwrap(), "a read moved the signal");

    // A mint is a movement even though it issues no position, the
    // epoch being half of what every watcher is holding.
    let minted = fixture.store.mint_epoch(&OPERATOR).await.unwrap();
    changes.changed().await.unwrap();
    assert_eq!(*changes.borrow_and_update(), minted);
}

#[tokio::test]
async fn the_view_count_through_the_trait_is_the_count_the_store_keeps() {
    let fixture = TwoNetworks::new("live-views-trait").await;

    // The census is the ground truth -- it is what the threads
    // themselves count in and out of -- and the trait method is what
    // a control plane holding a `dyn BindingStore` can reach. A bound
    // enforced on one and reported from the other is only worth
    // something while the two agree.
    let census = fixture.store.census_for_test();
    let store: &dyn BindingStore = &fixture.store;
    assert_eq!(store.live_views(), census.views());
    assert_eq!(store.live_views(), 0);

    let view = store.read().await.unwrap();
    // Read both networks through the one view, that being what a
    // consumer mirroring a multi-network scope holds.
    assert!(view.network(ALPHA).await.unwrap().is_some());
    assert!(view.network(BETA).await.unwrap().is_some());
    assert_eq!(store.live_views(), 1);
    assert_eq!(store.live_views(), census.views());

    let second = store.read().await.unwrap();
    assert_eq!(store.live_views(), 2);
    assert_eq!(store.live_views(), census.views());

    // Dropping a view joins its thread, so the count is back
    // deterministically rather than eventually.
    drop(second);
    assert_eq!(store.live_views(), 1);
    drop(view);
    assert_eq!(store.live_views(), 0);
    assert_eq!(store.live_views(), census.views());
}

#[tokio::test]
async fn a_mint_records_the_actor_that_made_it_and_when() {
    let fixture = TwoNetworks::new("mint-attribution").await;

    // The minter is named here rather than borrowed from the fixture,
    // so that the row cannot be showing the fixture's own writes.
    let minter = Actor::Peer(4242);
    fixture.clock.advance(DAY);

    let behind = fixture.behind_the_store();
    let before = events(&behind);

    let minted = fixture.store.mint_epoch(&minter).await.unwrap();
    let identity = fixture.store.identity().await.unwrap();

    assert_eq!(&identity.epoch, minted.epoch());
    assert_eq!(identity.minted_by, minter.as_recorded());
    assert_eq!(identity.minted_at, Some(FIXTURE_NOW + DAY));

    // The row is where a mint can be attributed at all: it appends no
    // event, so nothing in the history says who did it, and the
    // history is bounded anyway while this answer has to outlive
    // every consumer that resynced because of it.
    assert_eq!(events(&behind), before);

    // And both networks go on being written in the epoch the row
    // names, the mint having replaced one epoch for all of them.
    for network in [ALPHA, BETA] {
        let written = write_binding(&fixture, network, MAC_FOUR, in_pool(81)).await;
        assert_eq!(written.epoch(), &identity.epoch);
    }
}

#[tokio::test]
async fn a_store_whose_epoch_nobody_has_minted_says_so() {
    let fixture = TwoNetworks::new("mint-never").await;
    let identity = fixture.store.identity().await.unwrap();

    // The epoch the database was created with was generated by the
    // migration that made the file. No actor minted it and nothing
    // recorded an instant for it, and saying that plainly is what
    // keeps "has this store ever been minted" an answerable question.
    assert_eq!(identity.epoch, fixture.store.epoch());
    assert_eq!(identity.minted_by, "unrecorded");
    assert_eq!(identity.minted_at, None);

    // The word cannot be read as an actor: every actor this store
    // records carries its kind and a colon.
    assert!(!identity.minted_by.contains(':'));

    // Both networks are readable at that epoch, which is what makes
    // the sentinel a statement about the mint rather than about a
    // store that has not been used.
    let view = fixture.store.read().await.unwrap();
    assert_eq!(view.cursor().epoch(), &identity.epoch);
    for network in [ALPHA, BETA] {
        assert!(view.network(network).await.unwrap().is_some());
    }

    // And once it is minted the same read answers the mint instead.
    drop(view);
    let minted = fixture.store.mint_epoch(&OPERATOR).await.unwrap();
    let identity = fixture.store.identity().await.unwrap();
    assert_eq!(&identity.epoch, minted.epoch());
    assert_eq!(identity.minted_by, OPERATOR.as_recorded());
    assert_eq!(identity.minted_at, Some(FIXTURE_NOW));
}

// ---------------------------------------------------------------------
// The names a network publishes.
//
// Every test here puts the same zone suffix and the same record name in
// both of the fixture's networks, at different addresses. That is
// stronger than the rest of this suite's two networks over one address
// range, and it is stronger for a reason: from the moment the store
// holds names, two networks can collide on a name as well as on an
// address, and a name served out of the wrong network's zone is a
// working connection to somebody else's machine rather than a
// connection that fails.
// ---------------------------------------------------------------------

/// The address the first network answers the shared name with.
const ALPHA_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 5);
/// The address the second network answers the same name with.
const BETA_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 6);

/// Give both networks a zone for the same suffix.
async fn publish(fixture: &TwoNetworks, ttl: i64) {
    for network in [ALPHA, BETA] {
        fixture
            .store
            .create_zone(&OPERATOR, network, ZONE_SUFFIX, ttl)
            .await
            .unwrap_or_else(|error| panic!("a zone for {network}: {error}"));
    }
}

/// Write a record and read it back as the store now holds it.
async fn write_record(
    fixture: &TwoNetworks,
    network: &str,
    name: &str,
    data: RecordData,
) -> StaticRecord {
    fixture
        .store
        .create_static_record(&OPERATOR, network, name, &data)
        .await
        .unwrap_or_else(|error| panic!("a record for {name} in {network}: {error}"));

    let view = fixture.store.read().await.unwrap();
    view.static_record(network, name, &data)
        .await
        .unwrap()
        .expect("the record that was just written")
}

#[tokio::test]
async fn two_networks_publish_the_same_suffix_and_each_zone_is_its_own() {
    let fixture = TwoNetworks::new("zones-two-networks").await;

    // The same suffix in both, which is the configuration this phase
    // exists to serve rather than a conflict to refuse -- and with
    // different TTLs, so that a zone read out of the wrong network
    // would be visible in the answer rather than only in the row.
    fixture
        .store
        .create_zone(&OPERATOR, ALPHA, ZONE_SUFFIX, ZONE_TTL)
        .await
        .unwrap();
    fixture
        .store
        .create_zone(&OPERATOR, BETA, ZONE_SUFFIX, 30)
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    for (network, ttl) in [(ALPHA, ZONE_TTL), (BETA, 30)] {
        let found = view
            .zone(network, ZONE_SUFFIX)
            .await
            .unwrap()
            .expect("the zone just published");

        assert_eq!(found.network, network, "a zone names its own network");
        assert_eq!(found.suffix, ZONE_SUFFIX);
        assert_eq!(found.ttl_seconds, ttl);
        assert_eq!(found.written_by, OPERATOR.as_recorded());

        // And the listing is the same answer, scoped the same way.
        let zones = view.zones(network).await.unwrap();
        assert_eq!(zones, vec![found]);
    }
}

#[tokio::test]
async fn a_zone_a_network_already_publishes_is_refused_and_the_other_is_untouched() {
    let fixture = TwoNetworks::new("zones-conflict").await;
    publish(&fixture, ZONE_TTL).await;

    let refusal = fixture
        .store
        .create_zone(&OPERATOR, ALPHA, ZONE_SUFFIX, 30)
        .await
        .unwrap_err();

    match &refusal {
        Error::Conflict { kind, id, held_by } => {
            assert_eq!(*kind, "zone");
            assert_eq!(id, ZONE_SUFFIX);
            assert!(held_by.contains(ALPHA), "{held_by}");
        }
        other => panic!("expected a conflict, got {other:?}"),
    }

    // Both zones still say what they said, so the refusal wrote
    // nothing -- including into the network that was not asked about.
    let view = fixture.store.read().await.unwrap();
    for network in [ALPHA, BETA] {
        let found = view.zone(network, ZONE_SUFFIX).await.unwrap().unwrap();
        assert_eq!(found.ttl_seconds, ZONE_TTL);
    }
}

#[tokio::test]
async fn two_networks_hold_one_name_at_different_addresses_and_each_answers_its_own() {
    let fixture = TwoNetworks::new("records-two-networks").await;
    publish(&fixture, ZONE_TTL).await;

    let alpha = write_record(&fixture, ALPHA, SHARED_NAME, RecordData::A(ALPHA_ADDRESS)).await;
    let beta = write_record(&fixture, BETA, SHARED_NAME, RecordData::A(BETA_ADDRESS)).await;

    assert_eq!(alpha.data, RecordData::A(ALPHA_ADDRESS));
    assert_eq!(beta.data, RecordData::A(BETA_ADDRESS));

    let view = fixture.store.read().await.unwrap();
    for (network, expected) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        // The probe a forward query is answered from, asked in each
        // network for the one name both of them hold.
        let found = view
            .static_records_named(network, SHARED_NAME)
            .await
            .unwrap();

        assert_eq!(found.len(), 1, "one record for one name in {network}");
        assert_eq!(found[0].network, network, "a record names its own network");
        assert_eq!(found[0].data, RecordData::A(expected));

        // And the other network's record is not reachable from here,
        // which is the whole of the property: the same name in two
        // networks is two unrelated machines.
        assert!(
            view.static_record(network, SHARED_NAME, &RecordData::A(expected))
                .await
                .unwrap()
                .is_some()
        );
    }
    assert!(
        view.static_record(ALPHA, SHARED_NAME, &RecordData::A(BETA_ADDRESS))
            .await
            .unwrap()
            .is_none(),
        "the second network's record is not the first network's"
    );
}

#[tokio::test]
async fn a_reverse_lookup_answers_from_the_network_it_was_asked_in() {
    let fixture = TwoNetworks::new("records-reverse").await;
    publish(&fixture, ZONE_TTL).await;

    // One address, held in both networks, under different names. This
    // is the case an index on the record data alone would answer with
    // whichever row the engine reached first.
    write_record(&fixture, ALPHA, SHARED_NAME, RecordData::A(ALPHA_ADDRESS)).await;
    write_record(&fixture, BETA, "kettle.lan", RecordData::A(ALPHA_ADDRESS)).await;

    let view = fixture.store.read().await.unwrap();
    for (network, expected) in [(ALPHA, SHARED_NAME), (BETA, "kettle.lan")] {
        let found = view
            .static_records_for_address(network, ALPHA_ADDRESS)
            .await
            .unwrap();

        assert_eq!(found.len(), 1, "one name for the address in {network}");
        assert_eq!(found[0].name, expected);
        assert_eq!(found[0].network, network);
    }

    // An address nothing holds reverses to nothing rather than to
    // somebody else's record.
    assert!(
        view.static_records_for_address(ALPHA, BETA_ADDRESS)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn one_name_holds_several_records_and_only_an_identical_one_is_refused() {
    let fixture = TwoNetworks::new("records-several").await;
    publish(&fixture, ZONE_TTL).await;

    // Two addresses for one name, in both networks: a service on two
    // hosts, and the case the record's identity includes its data for.
    for network in [ALPHA, BETA] {
        for address in [ALPHA_ADDRESS, BETA_ADDRESS] {
            fixture
                .store
                .create_static_record(&OPERATOR, network, SHARED_NAME, &RecordData::A(address))
                .await
                .unwrap();
        }
    }

    let view = fixture.store.read().await.unwrap();
    for network in [ALPHA, BETA] {
        let found = view
            .static_records_named(network, SHARED_NAME)
            .await
            .unwrap();
        assert_eq!(found.len(), 2, "both records in {network}");
        assert_eq!(
            found
                .iter()
                .map(|record| record.data.clone())
                .collect::<Vec<RecordData>>(),
            vec![RecordData::A(ALPHA_ADDRESS), RecordData::A(BETA_ADDRESS)]
        );
    }
    drop(view);

    // The same record again is the conflict, because the whole of a
    // record is its identity and there is no second answer to give.
    let refusal = fixture
        .store
        .create_static_record(&OPERATOR, ALPHA, SHARED_NAME, &RecordData::A(ALPHA_ADDRESS))
        .await
        .unwrap_err();

    match &refusal {
        Error::Conflict { kind, id, .. } => {
            assert_eq!(*kind, "static record");
            assert_eq!(id, "printer.lan/a/10.0.0.5");
        }
        other => panic!("expected a conflict, got {other:?}"),
    }
}

#[tokio::test]
async fn a_name_is_held_in_the_form_a_query_compares() {
    let fixture = TwoNetworks::new("records-canonical").await;

    // A DNS name is case-insensitive and a query arrives in whatever
    // case the client sent, so the store holds one row for one name
    // and that row is the lower-cased form. The trailing dot goes the
    // same way: a name with one and a name without are the same name.
    for network in [ALPHA, BETA] {
        fixture
            .store
            .create_zone(&OPERATOR, network, "LAN.", ZONE_TTL)
            .await
            .unwrap();
        fixture
            .store
            .create_static_record(
                &OPERATOR,
                network,
                "Printer.LAN.",
                &RecordData::A(ALPHA_ADDRESS),
            )
            .await
            .unwrap();
    }

    let view = fixture.store.read().await.unwrap();
    for network in [ALPHA, BETA] {
        let zones = view.zones(network).await.unwrap();
        assert_eq!(zones.len(), 1);
        assert_eq!(zones[0].suffix, ZONE_SUFFIX);

        let records = view.static_records(network).await.unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].name, SHARED_NAME);

        // And every spelling of the name finds it, which is what makes
        // the canonical form a property of the lookup rather than a
        // tidying of the row.
        for spelling in ["printer.lan", "PRINTER.LAN", "Printer.Lan.", "printer.lan."] {
            assert_eq!(
                view.static_records_named(network, spelling)
                    .await
                    .unwrap()
                    .len(),
                1,
                "{spelling} in {network}"
            );
        }
    }
    drop(view);

    // A second row for the same name in another case is therefore the
    // conflict, not a second record.
    assert!(matches!(
        fixture
            .store
            .create_static_record(
                &OPERATOR,
                ALPHA,
                "PRINTER.lan",
                &RecordData::A(ALPHA_ADDRESS)
            )
            .await,
        Err(Error::Conflict { .. })
    ));
}

#[tokio::test]
async fn a_suffix_the_wire_format_could_not_carry_is_refused() {
    let fixture = TwoNetworks::new("zones-invalid").await;

    // Each of these is a name no answer could be built from, and each
    // is refused where it arrives rather than stored and discovered
    // by whatever tried to publish it.
    let label = "a".repeat(64);
    // Inside the length limit every name in the store is held to, and
    // two octets over what the wire format can carry.
    let deep = ["a"; 128].join(".");
    let refused: [(&str, &str); 8] = [
        ("", "empty"),
        (".", "root"),
        ("a..b", "empty label"),
        (&label, "octets long"),
        (&deep, "octets on the wire"),
        ("under_score.lan", "letters, digits and hyphens"),
        ("-leading.lan", "hyphen"),
        ("trailing-.lan", "hyphen"),
    ];

    for (suffix, expected) in refused {
        let refusal = fixture
            .store
            .create_zone(&OPERATOR, ALPHA, suffix, ZONE_TTL)
            .await
            .unwrap_err();

        match &refusal {
            Error::Invalid { detail, .. } => assert!(
                detail.contains(expected),
                "{suffix:?} was refused as {detail:?}, which does not mention {expected:?}"
            ),
            other => panic!("expected {suffix:?} to be refused, got {other:?}"),
        }
    }

    // And neither network holds anything, so nothing was written on
    // the way to any of those refusals.
    let view = fixture.store.read().await.unwrap();
    for network in [ALPHA, BETA] {
        assert!(view.zones(network).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_query_for_a_name_the_store_could_not_hold_is_answered_with_nothing() {
    let fixture = TwoNetworks::new("records-hostile-name").await;
    publish(&fixture, ZONE_TTL).await;
    write_record(&fixture, ALPHA, SHARED_NAME, RecordData::A(ALPHA_ADDRESS)).await;
    write_record(&fixture, BETA, SHARED_NAME, RecordData::A(BETA_ADDRESS)).await;

    // The asymmetry with the test above, and the reason for it: a
    // query name is chosen by whoever sent the packet, so a name no
    // zone could hold is nothing held rather than an error path an
    // unauthenticated byte can reach.
    //
    // `under_score.lan` is in the list for *both* reasons at once now,
    // and that is deliberate: since the record types arrived it is a
    // name a record could legitimately be held at, so what it asserts
    // here is that nothing holds it -- while the same string asked for
    // as a *zone* is still a name no zone could have, the suffix
    // taking the host name's rule. One string, two rules, one answer.
    let view = fixture.store.read().await.unwrap();
    for network in [ALPHA, BETA] {
        for hostile in ["", "a..b", "under_score.lan", &"a".repeat(64)] {
            assert!(
                view.static_records_named(network, hostile)
                    .await
                    .unwrap()
                    .is_empty(),
                "{hostile:?} in {network}"
            );
            assert!(view.zone(network, hostile).await.unwrap().is_none());
        }
    }
}

#[tokio::test]
async fn a_record_outside_every_zone_is_refused() {
    let fixture = TwoNetworks::new("records-no-zone").await;
    publish(&fixture, ZONE_TTL).await;

    for network in [ALPHA, BETA] {
        // Inside no zone of this network, so a record for it would be
        // configured and never answered. Note that `notlan` is
        // refused too: a zone covers a name that ends in a dot and
        // the suffix, so an "ends with" comparison would have let
        // this one in.
        for outside in ["printer.example", "printer.notlan"] {
            let refusal = fixture
                .store
                .create_static_record(&OPERATOR, network, outside, &RecordData::A(ALPHA_ADDRESS))
                .await
                .unwrap_err();

            match &refusal {
                Error::Invalid { what, detail } => {
                    assert_eq!(*what, "static record");
                    assert!(detail.contains(network), "{detail}");
                }
                other => panic!("expected {outside} to be refused, got {other:?}"),
            }
        }

        // The zone's own apex is inside it, which is what makes a
        // record for the zone itself writable.
        fixture
            .store
            .create_static_record(
                &OPERATOR,
                network,
                ZONE_SUFFIX,
                &RecordData::A(ALPHA_ADDRESS),
            )
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_zone_with_records_inside_it_refuses_to_be_removed_and_names_one() {
    let fixture = TwoNetworks::new("zones-inhabited").await;
    publish(&fixture, ZONE_TTL).await;

    let alpha = write_record(&fixture, ALPHA, SHARED_NAME, RecordData::A(ALPHA_ADDRESS)).await;
    let beta = write_record(&fixture, BETA, SHARED_NAME, RecordData::A(BETA_ADDRESS)).await;

    let view = fixture.store.read().await.unwrap();
    let zones: Vec<_> = {
        let mut held = Vec::new();
        for network in [ALPHA, BETA] {
            held.push(view.zone(network, ZONE_SUFFIX).await.unwrap().unwrap());
        }
        held
    };
    drop(view);

    for zone in &zones {
        let refusal = fixture
            .store
            .delete_zone(&OPERATOR, &zone.network, ZONE_SUFFIX, &zone.cursor)
            .await
            .unwrap_err();

        match &refusal {
            Error::Conflict { kind, id, held_by } => {
                assert_eq!(*kind, "zone");
                assert_eq!(id, ZONE_SUFFIX);
                assert!(held_by.contains(SHARED_NAME), "{held_by}");
            }
            other => panic!("expected a refusal naming a record, got {other:?}"),
        }
    }

    // Removing the record lets the zone go, and only in the network
    // whose record was removed.
    fixture
        .store
        .delete_static_record(&OPERATOR, ALPHA, SHARED_NAME, &alpha.data, &alpha.cursor)
        .await
        .unwrap();

    let alpha_zone = &zones[0];
    fixture
        .store
        .delete_zone(&OPERATOR, ALPHA, ZONE_SUFFIX, &alpha_zone.cursor)
        .await
        .unwrap();

    let beta_zone = &zones[1];
    assert!(matches!(
        fixture
            .store
            .delete_zone(&OPERATOR, BETA, ZONE_SUFFIX, &beta_zone.cursor)
            .await,
        Err(Error::Conflict { .. })
    ));

    let view = fixture.store.read().await.unwrap();
    assert!(view.zone(ALPHA, ZONE_SUFFIX).await.unwrap().is_none());
    assert!(view.zone(BETA, ZONE_SUFFIX).await.unwrap().is_some());
    assert_eq!(
        view.static_records_named(BETA, SHARED_NAME).await.unwrap()[0].data,
        beta.data
    );
}

#[tokio::test]
async fn a_zone_changed_from_a_stale_position_is_refused() {
    let fixture = TwoNetworks::new("zones-stale").await;
    publish(&fixture, ZONE_TTL).await;

    let view = fixture.store.read().await.unwrap();
    let mut stale = Vec::new();
    for network in [ALPHA, BETA] {
        stale.push(view.zone(network, ZONE_SUFFIX).await.unwrap().unwrap());
    }
    drop(view);

    // One change lands, so the position each caller read is no longer
    // the position the zone is at.
    for zone in &stale {
        fixture
            .store
            .update_zone(&OPERATOR, &zone.network, ZONE_SUFFIX, &zone.cursor, 30)
            .await
            .unwrap();
    }

    for zone in &stale {
        let refusal = fixture
            .store
            .update_zone(&OPERATOR, &zone.network, ZONE_SUFFIX, &zone.cursor, 60)
            .await
            .unwrap_err();

        assert!(
            matches!(&refusal, Error::Changed { kind, id, .. } if *kind == "zone" && id == ZONE_SUFFIX),
            "{refusal:?}"
        );
    }

    let view = fixture.store.read().await.unwrap();
    for network in [ALPHA, BETA] {
        let found = view.zone(network, ZONE_SUFFIX).await.unwrap().unwrap();
        assert_eq!(
            found.ttl_seconds, 30,
            "the second change in {network} was refused"
        );
    }
}

#[tokio::test]
async fn a_ttl_every_resolver_would_read_as_zero_is_refused_and_zero_itself_is_not() {
    let fixture = TwoNetworks::new("zones-ttl").await;

    for network in [ALPHA, BETA] {
        for refused in [-1, i64::from(i32::MAX) + 1] {
            let refusal = fixture
                .store
                .create_zone(&OPERATOR, network, ZONE_SUFFIX, refused)
                .await
                .unwrap_err();

            assert!(
                matches!(&refusal, Error::Invalid { what, .. } if *what == "record TTL"),
                "{refusal:?}"
            );
        }

        // Zero is a TTL and not a sentinel: it is how a record that
        // may stop being true between one query and the next says so.
        fixture
            .store
            .create_zone(&OPERATOR, network, ZONE_SUFFIX, 0)
            .await
            .unwrap();
    }

    let view = fixture.store.read().await.unwrap();
    for network in [ALPHA, BETA] {
        assert_eq!(
            view.zone(network, ZONE_SUFFIX)
                .await
                .unwrap()
                .unwrap()
                .ttl_seconds,
            0
        );
    }
}

#[tokio::test]
async fn two_networks_forward_to_their_own_resolvers_and_none_means_no_forwarding() {
    let fixture = TwoNetworks::new("resolvers-two-networks").await;

    // A network with no resolvers does not forward, and the absence of
    // these rows is the whole of that configuration rather than a flag
    // beside it.
    let view = fixture.store.read().await.unwrap();
    for network in [ALPHA, BETA] {
        assert!(view.upstream_resolvers(network).await.unwrap().is_empty());
    }
    drop(view);

    let upstreams = [
        (ALPHA, Ipv4Addr::new(192, 168, 1, 1)),
        (BETA, Ipv4Addr::new(192, 168, 2, 1)),
    ];
    for (network, address) in upstreams {
        fixture
            .store
            .create_upstream_resolver(&OPERATOR, network, address)
            .await
            .unwrap();
    }

    let view = fixture.store.read().await.unwrap();
    for (network, address) in upstreams {
        let found = view.upstream_resolvers(network).await.unwrap();

        assert_eq!(found.len(), 1, "one resolver in {network}");
        assert_eq!(found[0].network, network);
        assert_eq!(found[0].address, address);
        assert_eq!(found[0].written_by, OPERATOR.as_recorded());
    }

    // And neither network can see the other's, which is what makes
    // forwarding opt-in per network rather than a global switch.
    assert!(
        view.upstream_resolver(ALPHA, Ipv4Addr::new(192, 168, 2, 1))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn a_resolver_a_network_already_forwards_to_is_refused_and_a_stale_removal_is_too() {
    let fixture = TwoNetworks::new("resolvers-conflict").await;

    // The same resolver in both networks, which is the ordinary case:
    // two networks may legitimately forward to one address.
    let upstream = Ipv4Addr::new(192, 168, 1, 1);
    for network in [ALPHA, BETA] {
        fixture
            .store
            .create_upstream_resolver(&OPERATOR, network, upstream)
            .await
            .unwrap();

        let refusal = fixture
            .store
            .create_upstream_resolver(&OPERATOR, network, upstream)
            .await
            .unwrap_err();

        assert!(
            matches!(&refusal, Error::Conflict { kind, id, .. }
                     if *kind == "upstream resolver" && id == "192.168.1.1"),
            "{refusal:?}"
        );
    }

    let view = fixture.store.read().await.unwrap();
    let mut held = Vec::new();
    for network in [ALPHA, BETA] {
        held.push(
            view.upstream_resolver(network, upstream)
                .await
                .unwrap()
                .unwrap(),
        );
    }
    drop(view);

    // A removal from a position the resolver is no longer at is
    // refused, even though nothing about a resolver can be changed:
    // what moved it was the write below.
    let elsewhere = Ipv4Addr::new(192, 168, 1, 2);
    fixture
        .store
        .create_upstream_resolver(&OPERATOR, ALPHA, elsewhere)
        .await
        .unwrap();

    for resolver in &held {
        fixture
            .store
            .delete_upstream_resolver(&OPERATOR, &resolver.network, upstream, &resolver.cursor)
            .await
            .unwrap();

        let refusal = fixture
            .store
            .delete_upstream_resolver(&OPERATOR, &resolver.network, upstream, &resolver.cursor)
            .await
            .unwrap_err();

        assert!(
            matches!(&refusal, Error::NotFound { kind, .. } if *kind == "upstream resolver"),
            "{refusal:?}"
        );
    }

    let view = fixture.store.read().await.unwrap();
    assert_eq!(
        view.upstream_resolvers(ALPHA)
            .await
            .unwrap()
            .into_iter()
            .map(|resolver| resolver.address)
            .collect::<Vec<Ipv4Addr>>(),
        vec![elsewhere]
    );
    assert!(view.upstream_resolvers(BETA).await.unwrap().is_empty());
}

#[tokio::test]
async fn two_networks_forward_their_own_names_and_none_means_the_zone_answers() {
    let fixture = TwoNetworks::new("forward-names-two-networks").await;
    publish(&fixture, ZONE_TTL).await;

    // No rows is the configuration in which every name inside the
    // zone is answered out of the zone, and the absence of these rows
    // is the whole of that rather than a flag beside it.
    let view = fixture.store.read().await.unwrap();
    for network in [ALPHA, BETA] {
        assert!(view.forward_names(network).await.unwrap().is_empty());
    }
    drop(view);

    // The same name in both networks, sent to a different resolver by
    // each. This is the two-network shape the whole suite is built
    // around applied to the one configuration that lets a name leave
    // the box: a row read out of the wrong network would send a
    // household's challenge name to somebody else's resolver.
    let resolvers = [
        (ALPHA, Ipv4Addr::new(192, 168, 1, 1)),
        (BETA, Ipv4Addr::new(192, 168, 2, 1)),
    ];
    for (network, address) in resolvers {
        fixture
            .store
            .create_forward_name(&OPERATOR, network, FORWARDED_NAME, address)
            .await
            .unwrap();
    }

    // And one name only alpha forwards, so that the length of each
    // list is an assertion too: beta holding two rows would be beta
    // holding alpha's.
    let only_alpha = format!("deep.{FORWARDED_NAME}");
    fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, &only_alpha, Ipv4Addr::new(192, 168, 1, 2))
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    for (network, address) in resolvers {
        let found = view.forward_names(network).await.unwrap();
        let expected = if network == ALPHA { 2 } else { 1 };

        assert_eq!(found.len(), expected, "the forwarded names of {network}");
        let at_the_shared_name = found
            .iter()
            .find(|row| row.name == FORWARDED_NAME)
            .unwrap_or_else(|| panic!("{FORWARDED_NAME} is not forwarded in {network}"));
        assert_eq!(at_the_shared_name.network, network);
        assert_eq!(at_the_shared_name.address, address);
        assert_eq!(at_the_shared_name.written_by, OPERATOR.as_recorded());
    }

    assert_eq!(
        view.forward_names(BETA)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.name)
            .collect::<Vec<String>>(),
        vec![FORWARDED_NAME.to_owned()],
        "beta can see a name only alpha forwards"
    );
}

#[tokio::test]
async fn one_name_sent_to_two_resolvers_is_two_rows_and_the_same_pair_twice_is_refused() {
    let fixture = TwoNetworks::new("forward-names-conflict").await;
    publish(&fixture, ZONE_TTL).await;

    let first = Ipv4Addr::new(1, 1, 1, 1);
    let second = Ipv4Addr::new(8, 8, 8, 8);

    // Two resolvers for one name is the ordinary case -- the address
    // is in the key, so this is one exception with two places to ask
    // -- and the same pair again is not.
    for address in [first, second] {
        fixture
            .store
            .create_forward_name(&OPERATOR, ALPHA, FORWARDED_NAME, address)
            .await
            .unwrap();
    }

    let refusal = fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, FORWARDED_NAME, first)
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, Error::Conflict { kind, id, .. }
                 if *kind == "forwarded name" && id == "_acme-challenge.lan/1.1.1.1"),
        "{refusal:?}"
    );

    let view = fixture.store.read().await.unwrap();
    let held = view.forward_names(ALPHA).await.unwrap();
    assert_eq!(
        held.iter()
            .map(|row| row.address)
            .collect::<Vec<Ipv4Addr>>(),
        vec![first, second]
    );
    drop(view);

    // A removal from a position the row is no longer at is refused,
    // although nothing about one of these can be changed: what moves
    // the position a caller holds is another write, and a caller
    // acting on a stale read is told rather than silently removing
    // the exception a second operator had just put back.
    fixture
        .store
        .delete_forward_name(&OPERATOR, ALPHA, FORWARDED_NAME, first, &held[0].cursor)
        .await
        .unwrap();

    let refusal = fixture
        .store
        .delete_forward_name(&OPERATOR, ALPHA, FORWARDED_NAME, first, &held[0].cursor)
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, Error::NotFound { kind, .. } if *kind == "forwarded name"),
        "{refusal:?}"
    );

    // And the other resolver for that name is untouched, which is
    // what makes the address part of the identity rather than a
    // column: removing one place to ask is not removing the
    // exception.
    let view = fixture.store.read().await.unwrap();
    assert_eq!(
        view.forward_names(ALPHA)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.address)
            .collect::<Vec<Ipv4Addr>>(),
        vec![second]
    );
}

#[tokio::test]
async fn a_forwarded_name_outside_every_zone_is_refused_and_so_is_one_at_a_zones_apex() {
    let fixture = TwoNetworks::new("forward-names-refusals").await;
    publish(&fixture, ZONE_TTL).await;

    let resolver = Ipv4Addr::new(1, 1, 1, 1);

    // A name no zone of this network contains. Refused because this
    // table says which names are excepted from a zone's authority,
    // and a name the network was never authoritative for has no
    // authority to be excepted from -- which resolver *it* goes to is
    // the upstream resolver list's question.
    let refusal = fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, "challenge.example.org", resolver)
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, Error::Invalid { what, detail }
                 if *what == "forwarded name" && detail.contains("falls inside none")),
        "{refusal:?}"
    );

    // And the zone's own apex, which would cover the zone entire and
    // leave every record in it unanswered with nothing saying so. The
    // refusal names the zone, because the remedy is to stop
    // publishing it rather than to spell the row differently.
    let refusal = fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, ZONE_SUFFIX, resolver)
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, Error::Invalid { what, detail }
                 if *what == "forwarded name" && detail.contains("is the whole of")),
        "{refusal:?}"
    );

    // Neither wrote anything, in either network.
    let view = fixture.store.read().await.unwrap();
    for network in [ALPHA, BETA] {
        assert!(view.forward_names(network).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn a_zone_at_a_name_its_network_forwards_is_refused() {
    let fixture = TwoNetworks::new("forward-names-zone-mirror").await;
    publish(&fixture, ZONE_TTL).await;

    let resolver = Ipv4Addr::new(1, 1, 1, 1);
    let forwarded = format!("x.{ZONE_SUFFIX}");

    // Accepted, being inside the zone and deeper than its suffix,
    // which is what an exception carved out of a zone's authority is.
    fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, &forwarded, resolver)
        .await
        .expect("a forwarded name inside the zone");

    // And now that same name as a zone of its own, which is the
    // refusal above reached by writing the two rows in the other
    // order. A catalog registers a forwarder after a zone handler and
    // keys both by the name, so this zone would be answered by the
    // resolver and every record configured inside it would stop being
    // answered at all.
    let refusal = fixture
        .store
        .create_zone(&OPERATOR, ALPHA, &forwarded, ZONE_TTL)
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, Error::Conflict { kind, id, held_by }
                 if *kind == "zone"
                     && id == &forwarded
                     && held_by.contains("forwards the name")),
        "{refusal:?}"
    );

    {
        let view = fixture.store.read().await.unwrap();
        assert_eq!(
            view.zones(ALPHA).await.unwrap().len(),
            1,
            "the suffix published already, and nothing else"
        );
    }

    // The refusal is one network's. The other forwards nothing at
    // that name, so the same suffix is an ordinary zone there -- which
    // is the axis every name in this store travels on.
    fixture
        .store
        .create_zone(&OPERATOR, BETA, &forwarded, ZONE_TTL)
        .await
        .expect("a zone in the network that forwards nothing at that name");

    // And the removal of the zone the row sits inside is refused too,
    // naming the row. Letting it go would leave a forwarded name
    // excepted from no zone's authority, which is the row the write
    // path refuses outright -- reached by removing rather than by
    // writing.
    let held = {
        let view = fixture.store.read().await.unwrap();
        view.zone(ALPHA, ZONE_SUFFIX).await.unwrap().unwrap()
    };
    let refusal = fixture
        .store
        .delete_zone(&OPERATOR, ALPHA, ZONE_SUFFIX, &held.cursor)
        .await
        .unwrap_err();
    match &refusal {
        Error::Conflict { kind, id, held_by } => {
            assert_eq!(*kind, "zone");
            assert_eq!(id, ZONE_SUFFIX);
            assert!(held_by.contains(&forwarded), "{held_by}");
        }
        other => panic!("removing the zone of a forwarded name: {other:?}"),
    }

    // Removing the row is what lets the zone go.
    let row = {
        let view = fixture.store.read().await.unwrap();
        view.forward_name(ALPHA, &forwarded, resolver)
            .await
            .unwrap()
            .expect("the row that was written")
    };
    fixture
        .store
        .delete_forward_name(&OPERATOR, ALPHA, &forwarded, resolver, &row.cursor)
        .await
        .expect("the forwarded name goes");
    fixture
        .store
        .delete_zone(&OPERATOR, ALPHA, ZONE_SUFFIX, &held.cursor)
        .await
        .expect("and then the zone does");
}

#[tokio::test]
async fn a_forwarded_name_takes_a_records_grammar_and_not_a_host_names() {
    let fixture = TwoNetworks::new("forward-names-grammar").await;
    publish(&fixture, ZONE_TTL).await;

    let resolver = Ipv4Addr::new(1, 1, 1, 1);

    // The underscore is the whole point of the grammar this name
    // takes: the configuration this table exists for is spelled with
    // one, and a host name's rule would refuse the only shape anybody
    // has asked for. The spelling is canonicalised on the way in, so
    // a name typed with a trailing dot and in capitals is the same row
    // as one typed plainly.
    fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, "_ACME-Challenge.LAN.", resolver)
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();
    assert_eq!(
        view.forward_names(ALPHA)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.name)
            .collect::<Vec<String>>(),
        vec![FORWARDED_NAME.to_owned()]
    );
    drop(view);

    // A second write of the same name spelled differently is the
    // conflict rather than a second row, which is what canonicalising
    // on the way in buys.
    let refusal = fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, FORWARDED_NAME, resolver)
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, Error::Conflict { kind, .. } if *kind == "forwarded name"),
        "{refusal:?}"
    );

    // And a name the wire format cannot carry is refused here rather
    // than in whatever tried to route by it.
    let refusal = fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, "what ever.lan", resolver)
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, Error::Invalid { what, .. } if *what == "forwarded name"),
        "{refusal:?}"
    );
}

#[tokio::test]
async fn a_network_that_publishes_names_refuses_to_be_deleted_and_names_what_is_in_the_way() {
    let fixture = TwoNetworks::new("zones-restrict").await;
    publish(&fixture, ZONE_TTL).await;
    write_record(&fixture, ALPHA, SHARED_NAME, RecordData::A(ALPHA_ADDRESS)).await;
    write_record(&fixture, BETA, SHARED_NAME, RecordData::A(BETA_ADDRESS)).await;
    fixture
        .store
        .create_upstream_resolver(&OPERATOR, ALPHA, Ipv4Addr::new(192, 168, 1, 1))
        .await
        .unwrap();
    fixture
        .store
        .create_forward_name(
            &OPERATOR,
            ALPHA,
            FORWARDED_NAME,
            Ipv4Addr::new(192, 168, 1, 1),
        )
        .await
        .unwrap();

    // Every child table in this schema refuses the delete rather than
    // being quietly discarded with its parent, and the four added
    // here are no exception: a zone dropped with its network would
    // take a whole name space with it and the first symptom would be
    // a client resolving nothing, while a forwarded name dropped with
    // it would be a certificate renewal that stopped seeing its own
    // challenge record.
    let view = fixture.store.read().await.unwrap();
    let mut networks = Vec::new();
    for network in [ALPHA, BETA] {
        networks.push(view.network(network).await.unwrap().unwrap());
    }
    drop(view);

    for network in &networks {
        let refusal = fixture
            .store
            .delete_network(&OPERATOR, &network.name, &network.cursor)
            .await
            .unwrap_err();

        assert!(
            matches!(&refusal, Error::Conflict { kind, .. } if *kind == "network"),
            "{refusal:?}"
        );
    }

    let view = fixture.store.read().await.unwrap();
    for network in [ALPHA, BETA] {
        assert!(view.zone(network, ZONE_SUFFIX).await.unwrap().is_some());
    }
}

#[tokio::test]
async fn the_table_takes_every_record_type_the_code_knows() {
    let fixture = TwoNetworks::new("records-types").await;
    publish(&fixture, ZONE_TTL).await;

    // The constrained column and the enum are two lists of the same
    // thing, and this is what notices if they come apart. Written with
    // the engine directly, because the point is the constraint rather
    // than the interface: a type the code knows and the table refuses
    // is a record an operator could configure through a build that
    // then could not store it.
    let connection = fixture.behind_the_store();
    for kind in RecordType::ALL {
        for network in [ALPHA, BETA] {
            connection
                .execute(
                    "INSERT INTO static_record
                         (network, name, type, rdata, cursor_seq, written_by)
                     VALUES (?1, ?2, ?3, '10.0.0.5', 0, 'peer:0')",
                    rusqlite::params![network, SHARED_NAME, kind.as_str()],
                )
                .unwrap_or_else(|error| {
                    panic!("the table refused the type {kind} in {network}: {error}")
                });
        }
    }

    // And a type the code does not know is refused by the table, which
    // is the other half: the list is a list and not a comment.
    let refusal = connection
        .execute(
            "INSERT INTO static_record
                 (network, name, type, rdata, cursor_seq, written_by)
             VALUES (?1, ?2, 'aaaa', '::1', 0, 'peer:0')",
            rusqlite::params![ALPHA, SHARED_NAME],
        )
        .unwrap_err();

    match refusal {
        rusqlite::Error::SqliteFailure(failure, _) => {
            assert_eq!(failure.code, ErrorCode::ConstraintViolation);
        }
        other => panic!("the database accepted a type nothing answers: {other:?}"),
    }
}

/// The alias both networks hold, at different targets.
const ALIAS_NAME: &str = "www.lan";
/// What the first network's alias stands for.
const ALPHA_TARGET: &str = "printer.lan";
/// What the second network's stands for, which is a name only the
/// second network holds.
const BETA_TARGET: &str = "scanner.lan";

#[tokio::test]
async fn an_alias_round_trips_and_the_same_alias_in_two_networks_is_two_records() {
    let fixture = TwoNetworks::new("records-cname").await;
    publish(&fixture, ZONE_TTL).await;

    let alpha = write_record(
        &fixture,
        ALPHA,
        ALIAS_NAME,
        RecordData::Cname(ALPHA_TARGET.to_owned()),
    )
    .await;
    let beta = write_record(
        &fixture,
        BETA,
        ALIAS_NAME,
        RecordData::Cname(BETA_TARGET.to_owned()),
    )
    .await;

    assert_eq!(alpha.data, RecordData::Cname(ALPHA_TARGET.to_owned()));
    assert_eq!(beta.data, RecordData::Cname(BETA_TARGET.to_owned()));
    assert_eq!(alpha.data.record_type(), RecordType::Cname);

    // One name in two networks pointing at two targets, each read back
    // from its own: the isolation property on a record type whose data
    // is itself a name, which is the first type where a leak would
    // publish another network's name rather than its address.
    let view = fixture.store.read().await.unwrap();
    for (network, target) in [(ALPHA, ALPHA_TARGET), (BETA, BETA_TARGET)] {
        let found = view
            .static_records_named(network, ALIAS_NAME)
            .await
            .unwrap();
        assert_eq!(found.len(), 1, "one alias in {network}");
        assert_eq!(found[0].data, RecordData::Cname(target.to_owned()));
        assert_eq!(found[0].network, network);
    }

    // And neither holds the other's.
    assert!(
        view.static_record(
            ALPHA,
            ALIAS_NAME,
            &RecordData::Cname(BETA_TARGET.to_owned())
        )
        .await
        .unwrap()
        .is_none(),
        "the first network held the second's alias"
    );
}

#[tokio::test]
async fn an_alias_is_canonicalised_and_may_hold_an_underscore() {
    let fixture = TwoNetworks::new("records-cname-canonical").await;
    publish(&fixture, ZONE_TTL).await;

    // The target goes through the record name's grammar: lowered, with
    // the root's trailing dot removed, so one alias cannot become two
    // rows. Written three ways, removed between each, because the
    // second spelling would otherwise be refused as the conflict it is
    // -- which is the same statement read from the other side.
    for written in ["PRINTER.LAN.", "printer.lan.", "Printer.Lan"] {
        fixture
            .store
            .create_static_record(
                &OPERATOR,
                ALPHA,
                ALIAS_NAME,
                &RecordData::Cname(written.to_owned()),
            )
            .await
            .unwrap_or_else(|error| panic!("{written:?} was refused: {error}"));

        let view = fixture.store.read().await.unwrap();
        let found = view.static_records_named(ALPHA, ALIAS_NAME).await.unwrap();
        assert_eq!(found.len(), 1, "{written:?} made a second row");
        assert_eq!(found[0].data, RecordData::Cname(ALPHA_TARGET.to_owned()));
        let held = found[0].clone();
        drop(view);

        fixture
            .store
            .delete_static_record(&OPERATOR, ALPHA, ALIAS_NAME, &held.data, &held.cursor)
            .await
            .unwrap();
    }

    // An underscore in the owner name and in the target, which RFC
    // 2181 section 11 allows and the reference implementation was
    // measured accepting.
    write_record(
        &fixture,
        ALPHA,
        "_acme-challenge.lan",
        RecordData::Cname("_acme-challenge.elsewhere.lan".to_owned()),
    )
    .await;
}

#[tokio::test]
async fn a_text_record_holds_one_string_and_two_and_refuses_an_overlong_one() {
    let fixture = TwoNetworks::new("records-txt").await;
    publish(&fixture, ZONE_TTL).await;

    // One string and two, which is the distinction RFC 1035 section
    // 3.3.14 makes and the one the reference implementation was
    // measured carrying inside a single record rather than as two
    // records (`dns-txt-rdata-is-character-strings`).
    let one = write_record(
        &fixture,
        ALPHA,
        SHARED_NAME,
        RecordData::Txt(vec!["hello".to_owned()]),
    )
    .await;
    let two = write_record(
        &fixture,
        ALPHA,
        SHARED_NAME,
        RecordData::Txt(vec!["one".to_owned(), "two".to_owned()]),
    )
    .await;

    assert_eq!(one.data.rdata(), "\"hello\"");
    assert_eq!(two.data.rdata(), "\"one\" \"two\"");

    // Two rows and not one: the data is a component of the key, so a
    // name holding two text records holds two records.
    let view = fixture.store.read().await.unwrap();
    assert_eq!(
        view.static_records_named(ALPHA, SHARED_NAME)
            .await
            .unwrap()
            .len(),
        2
    );
    drop(view);

    // A string over the bound a length octet can describe is refused,
    // and the refusal names the bound so that an operator knows to
    // write the value as several strings.
    let refusal = fixture
        .store
        .create_static_record(
            &OPERATOR,
            ALPHA,
            SHARED_NAME,
            &RecordData::Txt(vec!["x".repeat(256)]),
        )
        .await
        .unwrap_err();

    match refusal {
        Error::Invalid { detail, .. } => {
            assert!(detail.contains("255"), "{detail}");
            assert!(detail.contains("256 octets"), "{detail}");
        }
        other => panic!("the store took a 256-octet character-string: {other:?}"),
    }

    // A record with no string at all is refused, and one empty string
    // is not the same thing: that is a record with one octet of data.
    assert!(
        fixture
            .store
            .create_static_record(&OPERATOR, ALPHA, SHARED_NAME, &RecordData::Txt(Vec::new()))
            .await
            .is_err()
    );
    write_record(
        &fixture,
        ALPHA,
        SHARED_NAME,
        RecordData::Txt(vec![String::new()]),
    )
    .await;
}

#[tokio::test]
async fn a_text_records_strings_have_one_spelling_however_they_are_written() {
    let fixture = TwoNetworks::new("records-txt-canonical").await;
    publish(&fixture, ZONE_TTL).await;

    // The column is a key component, so two spellings of one list of
    // strings would be two rows for one configured record. Every
    // spelling below parses to the same record and renders to the one
    // form the column holds.
    let first = RecordData::parse(RecordType::Txt, "hello").unwrap();
    for spelling in ["hello", "\"hello\"", "  hello  ", "\"hello\"  "] {
        let parsed = RecordData::parse(RecordType::Txt, spelling)
            .unwrap_or_else(|error| panic!("{spelling:?} was refused: {error}"));
        assert_eq!(parsed, first, "{spelling:?}");
        assert_eq!(parsed.rdata(), "\"hello\"");
    }

    // Two strings, where the separator is what distinguishes one
    // record holding two from one holding a space.
    assert_eq!(
        RecordData::parse(RecordType::Txt, "\"one\" \"two\"").unwrap(),
        RecordData::Txt(vec!["one".to_owned(), "two".to_owned()])
    );
    assert_eq!(
        RecordData::parse(RecordType::Txt, "\"one two\"").unwrap(),
        RecordData::Txt(vec!["one two".to_owned()])
    );

    // A quote and a backslash inside a string survive the round trip
    // through the two escapes the rendering uses.
    let awkward = RecordData::Txt(vec!["a\"b\\c".to_owned()]);
    assert_eq!(awkward.rdata(), "\"a\\\"b\\\\c\"");
    assert_eq!(
        RecordData::parse(RecordType::Txt, &awkward.rdata()).unwrap(),
        awkward
    );

    // A control character is refused rather than escaped, so a record
    // cannot carry a newline into a log line; and the two shapes that
    // have no one reading are refused rather than guessed at.
    for refused in ["a\nb", "\"a\tb\"", "\"unclosed", "a\\b", "\"\\n\""] {
        assert!(
            RecordData::parse(RecordType::Txt, refused).is_err(),
            "{refused:?} was accepted"
        );
    }

    write_record(&fixture, ALPHA, SHARED_NAME, awkward.clone()).await;
    let view = fixture.store.read().await.unwrap();
    assert_eq!(
        view.static_records_named(ALPHA, SHARED_NAME).await.unwrap()[0].data,
        awkward,
        "the record did not survive the column"
    );
}

#[tokio::test]
async fn an_alias_and_another_type_at_one_name_are_refused_in_both_directions() {
    let fixture = TwoNetworks::new("records-cname-collision").await;
    publish(&fixture, ZONE_TTL).await;

    // RFC 1034 section 3.6.2 allows no other data at a name an alias
    // is held at, and the store's key would hold both perfectly
    // happily -- so the rule is the write path's, in both directions,
    // because an operator writes the two records in whichever order
    // they happen to.
    write_record(&fixture, ALPHA, SHARED_NAME, RecordData::A(ALPHA_ADDRESS)).await;
    let refusal = fixture
        .store
        .create_static_record(
            &OPERATOR,
            ALPHA,
            SHARED_NAME,
            &RecordData::Cname(ALPHA_TARGET.to_owned()),
        )
        .await
        .unwrap_err();
    match &refusal {
        Error::Conflict { held_by, .. } => {
            assert!(held_by.contains("3.6.2"), "{held_by}");
            assert!(held_by.contains("of type a"), "{held_by}");
        }
        other => panic!("an alias joined an address record: {other:?}"),
    }

    // The same name in the other network takes the alias, which is
    // what makes this a rule about one network's node rather than
    // about a name.
    write_record(
        &fixture,
        BETA,
        SHARED_NAME,
        RecordData::Cname(ALPHA_TARGET.to_owned()),
    )
    .await;

    // And the other direction: a record of another type at a name that
    // already holds an alias, plus a second alias, which is other data
    // as far as the first alias is concerned.
    for refused in [
        RecordData::A(BETA_ADDRESS),
        RecordData::Txt(vec!["hello".to_owned()]),
        RecordData::Cname(BETA_TARGET.to_owned()),
    ] {
        let refusal = fixture
            .store
            .create_static_record(&OPERATOR, BETA, SHARED_NAME, &refused)
            .await
            .unwrap_err();

        match &refusal {
            Error::Conflict { held_by, .. } => {
                assert!(held_by.contains("3.6.2"), "{held_by}");
                assert!(held_by.contains("of type cname"), "{held_by}");
            }
            other => panic!("{refused:?} joined an alias: {other:?}"),
        }
    }

    // A text record and an address record at one name are not a
    // collision: the rule is about an alias and nothing else.
    write_record(
        &fixture,
        ALPHA,
        SHARED_NAME,
        RecordData::Txt(vec!["hello".to_owned()]),
    )
    .await;
}

#[tokio::test]
async fn an_alias_at_a_zones_apex_is_refused_and_another_type_there_is_not() {
    let fixture = TwoNetworks::new("records-cname-apex").await;
    publish(&fixture, ZONE_TTL).await;

    // The apex answers two records nobody wrote -- the zone's SOA and
    // its NS -- and neither is a row in this table, so the read the
    // collision check makes cannot see them. The suffix is what it
    // compares against instead, which is why this one is decidable on
    // the write path where the projection case is not.
    let refusal = fixture
        .store
        .create_static_record(
            &OPERATOR,
            ALPHA,
            ZONE_SUFFIX,
            &RecordData::Cname(format!("elsewhere.{ZONE_SUFFIX}")),
        )
        .await
        .unwrap_err();
    match &refusal {
        Error::Conflict { kind, held_by, .. } => {
            assert_eq!(*kind, "static record");
            assert!(held_by.contains("is the apex of"), "{held_by}");
            assert!(held_by.contains("3.6.2"), "{held_by}");
        }
        other => panic!("an alias at the apex: {other:?}"),
    }

    // And the rule is the alias's and not the apex's. An address
    // record and a text record at a zone's own name are ordinary
    // records, the apex being a name like any other for the types an
    // operator can write.
    write_record(&fixture, ALPHA, ZONE_SUFFIX, RecordData::A(ALPHA_ADDRESS)).await;
    write_record(
        &fixture,
        ALPHA,
        ZONE_SUFFIX,
        RecordData::Txt(vec!["v=spf1 -all".to_owned()]),
    )
    .await;

    // And the same collision reached by writing the two rows in the
    // other order: an alias deeper in the zone, which is an ordinary
    // record, and then a zone of its own at that name, which would
    // make it an apex. Refused naming the alias, the remedy being to
    // remove it.
    let deeper = format!("x.{ZONE_SUFFIX}");
    write_record(
        &fixture,
        ALPHA,
        &deeper,
        RecordData::Cname(format!("elsewhere.{ZONE_SUFFIX}")),
    )
    .await;

    let refusal = fixture
        .store
        .create_zone(&OPERATOR, ALPHA, &deeper, ZONE_TTL)
        .await
        .unwrap_err();
    match &refusal {
        Error::Conflict { kind, id, held_by } => {
            assert_eq!(*kind, "zone");
            assert_eq!(id, &deeper);
            assert!(held_by.contains("holds an alias at"), "{held_by}");
            assert!(held_by.contains("3.6.2"), "{held_by}");
        }
        other => panic!("a zone at a name an alias stands at: {other:?}"),
    }
}

#[tokio::test]
async fn a_forwarded_name_and_a_record_at_or_beneath_it_refuse_each_other() {
    let fixture = TwoNetworks::new("forward-names-record-mirror").await;
    publish(&fixture, ZONE_TTL).await;

    let resolver = Ipv4Addr::new(1, 1, 1, 1);
    let forwarded = format!("printer.{ZONE_SUFFIX}");
    let beneath = format!("a.{forwarded}");

    // The record first. A forwarder is keyed by its own name and a
    // read walks labels from the most specific, so a forwarder here is
    // reached before the zone this record is answered from and the
    // record stops being answered with nothing saying so.
    write_record(&fixture, ALPHA, &forwarded, RecordData::A(ALPHA_ADDRESS)).await;

    let refusal = fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, &forwarded, resolver)
        .await
        .unwrap_err();
    match &refusal {
        Error::Conflict { kind, id, held_by } => {
            assert_eq!(*kind, "forwarded name");
            assert_eq!(id, &forwarded);
            assert!(held_by.contains("holds the record"), "{held_by}");
            assert!(held_by.contains(&forwarded), "{held_by}");
        }
        other => panic!("forwarding a name a record stands at: {other:?}"),
    }

    // And the subtree, which is the half an equality would miss: a
    // forwarder takes everything under its name, so a record one label
    // deeper is as unanswerable behind it as one at the name itself.
    write_record(&fixture, ALPHA, &beneath, RecordData::A(ALPHA_ADDRESS)).await;

    let refusal = fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, &forwarded, resolver)
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, Error::Conflict { held_by, .. } if held_by.contains("at or beneath")),
        "{refusal:?}"
    );

    // The other write order, in the other network, which is both the
    // mirror and the isolation: BETA holds no record at that name, so
    // the row it refused ALPHA is an ordinary exception here.
    fixture
        .store
        .create_forward_name(&OPERATOR, BETA, &forwarded, resolver)
        .await
        .expect("a forwarded name in the network holding no record there");

    for name in [&forwarded, &beneath] {
        let refusal = fixture
            .store
            .create_static_record(&OPERATOR, BETA, name, &RecordData::A(ALPHA_ADDRESS))
            .await
            .unwrap_err();
        match &refusal {
            Error::Conflict { kind, held_by, .. } => {
                assert_eq!(*kind, "static record");
                assert!(held_by.contains("forwards the name"), "{held_by}");
                assert!(held_by.contains(&forwarded), "{held_by}");
            }
            other => panic!("a record at or beneath a forwarded name: {other:?}"),
        }
    }

    // A record *above* the forwarded name is not this question. That
    // name is still answered out of its zone, the forwarder taking
    // only what is beneath it, so refusing here would be refusing on
    // a name nothing had happened to.
    write_record(&fixture, BETA, ZONE_SUFFIX, RecordData::A(ALPHA_ADDRESS)).await;
}

#[tokio::test]
async fn a_name_an_underscore_only_makes_look_alike_is_not_beneath_a_forwarded_name() {
    let fixture = TwoNetworks::new("forward-names-underscore-escape").await;
    publish(&fixture, ZONE_TTL).await;

    // `_acme-challenge` is the shape the forward-name table exists
    // for, and the underscore in it is one of `LIKE`'s two wildcards.
    // The comparisons that ask whether a name is beneath a forwarded
    // name put that name on the pattern side, so an unescaped `_`
    // there matches any character and these two rows -- which share
    // no name at all -- would refuse each other.
    let resolver = Ipv4Addr::new(9, 9, 9, 9);
    let challenge = format!("_acme-challenge.{ZONE_SUFFIX}");
    let lookalike = format!("x.Qacme-challenge.{ZONE_SUFFIX}");

    // The record first, then the forwarded name: the escape is on the
    // parameter here.
    write_record(&fixture, ALPHA, &lookalike, RecordData::A(ALPHA_ADDRESS)).await;
    fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, &challenge, resolver)
        .await
        .expect("a forwarded name no record is beneath");

    // And the other order in the other network, where the escape is on
    // the column instead.
    fixture
        .store
        .create_forward_name(&OPERATOR, BETA, &challenge, resolver)
        .await
        .expect("the same row in the other network");
    write_record(&fixture, BETA, &lookalike, RecordData::A(ALPHA_ADDRESS)).await;

    // The literal underscore is still matched, which is what says the
    // escape narrowed the comparison rather than defeating it.
    let refusal = fixture
        .store
        .create_static_record(
            &OPERATOR,
            BETA,
            &format!("x.{challenge}"),
            &RecordData::A(ALPHA_ADDRESS),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, Error::Conflict { held_by, .. } if held_by.contains(&challenge)),
        "{refusal:?}"
    );
}

#[tokio::test]
async fn a_zone_beneath_a_forwarded_name_is_refused_in_either_order() {
    let fixture = TwoNetworks::new("forward-names-zone-subtree").await;
    publish(&fixture, ZONE_TTL).await;

    // A zone deeper than a forwarded name takes that subtree back from
    // the forwarder, because the deeper entry is what a read reaches
    // first -- leaving the row naming a resolver no query for those
    // names goes to, which is the renewal an exception exists for
    // quietly failing. The pair cannot be the `_acme-challenge` shape
    // this table was built for: a zone's suffix takes the host
    // grammar, which has no underscore, so these are two ordinary
    // labels.
    let resolver = Ipv4Addr::new(9, 9, 9, 9);
    let forwarded = format!("x.{ZONE_SUFFIX}");
    let deeper = format!("y.{forwarded}");

    fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, &forwarded, resolver)
        .await
        .expect("a forwarded name inside the zone");

    let refusal = fixture
        .store
        .create_zone(&OPERATOR, ALPHA, &deeper, ZONE_TTL)
        .await
        .unwrap_err();
    match &refusal {
        Error::Conflict { kind, id, held_by } => {
            assert_eq!(*kind, "zone");
            assert_eq!(id, &deeper);
            assert!(held_by.contains("forwards the name"), "{held_by}");
            assert!(held_by.contains("which covers"), "{held_by}");
            assert!(held_by.contains(&forwarded), "{held_by}");
        }
        other => panic!("a zone beneath a forwarded name: {other:?}"),
    }

    // And the other order: the deeper zone first, then the forwarded
    // name above it, which is the same pair of rows reached the way an
    // operator who configured the zone first would reach it.
    fixture
        .store
        .create_zone(&OPERATOR, BETA, &deeper, ZONE_TTL)
        .await
        .expect("a zone nothing is forwarded above");

    let refusal = fixture
        .store
        .create_forward_name(&OPERATOR, BETA, &forwarded, resolver)
        .await
        .unwrap_err();
    match &refusal {
        Error::Conflict { kind, id, held_by } => {
            assert_eq!(*kind, "forwarded name");
            assert_eq!(id, &forwarded);
            assert!(held_by.contains("publishes the zone"), "{held_by}");
            assert!(held_by.contains(&deeper), "{held_by}");
        }
        other => panic!("a forwarded name above a zone: {other:?}"),
    }

    // And the direction that is *not* refused, which is the one this
    // table exists for. A forwarded name is written inside a zone, so
    // a zone published above an existing exception leaves it exactly
    // where it was -- still the deepest entry, still reached first,
    // still excepted from the zone it was carved out of. Asserted
    // because the natural mistake here is to compare the two names
    // and refuse whenever they are related at all, which would make
    // a second zone above an exception impossible to publish.
    let outer = "b.a";
    let nested = format!("c.{outer}");
    fixture
        .store
        .create_zone(&OPERATOR, ALPHA, &nested, ZONE_TTL)
        .await
        .expect("an unrelated zone");
    fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, &format!("f.{nested}"), resolver)
        .await
        .expect("an exception carved out of it");
    fixture
        .store
        .create_zone(&OPERATOR, ALPHA, outer, ZONE_TTL)
        .await
        .expect("a zone published above an existing exception");
}

#[tokio::test]
async fn a_zone_suffix_with_no_room_for_the_names_it_derives_is_refused() {
    let fixture = TwoNetworks::new("zone-suffix-derived-room").await;

    // The wire's own arithmetic, one octet from the edge of what a
    // zone may be: a length octet per label and the root's zero, so
    // eighty-one two-character labels are two hundred and forty-four
    // octets -- every one the limit leaves once the eleven that
    // `hostmaster.` needs are taken out.
    let fits = ["aa"; 81].join(".");
    assert_eq!(crate::DERIVED_NAME_OCTETS, 11);

    fixture
        .store
        .create_zone(&OPERATOR, ALPHA, &fits, ZONE_TTL)
        .await
        .expect("a suffix with exactly the room the derived names need");

    // One character more in one label, which is one octet more on the
    // wire. Inside the limit a name is held to on its own and outside
    // it once the zone's own handler puts `hostmaster.` in front, so
    // the refusal belongs here rather than at the next catalog build,
    // where it would be an interface that stopped being served for a
    // write that was taken.
    let over = format!("a{fits}");
    let refusal = fixture
        .store
        .create_zone(&OPERATOR, ALPHA, &over, ZONE_TTL)
        .await
        .unwrap_err();
    match &refusal {
        Error::Invalid { what, detail } => {
            assert_eq!(*what, "zone suffix");
            assert!(detail.contains("245 octets"), "{detail}");
            assert!(detail.contains("244"), "{detail}");
            assert!(detail.contains("hostmaster"), "{detail}");
        }
        other => panic!("a suffix with no room for the derived names: {other:?}"),
    }
}

#[tokio::test]
async fn a_zone_a_deeper_zone_still_covers_goes_with_its_rows_in_place() {
    let fixture = TwoNetworks::new("zone-removal-nested").await;
    publish(&fixture, ZONE_TTL).await;

    // Zones nest, and a read reaches the most specific one covering a
    // name. So the rows a removal strands are the rows no remaining
    // zone covers more closely -- and refusing on a row an inner zone
    // still answers would make an operator dismantle the inner zone to
    // retire the outer one.
    let inner = format!("guest.{ZONE_SUFFIX}");
    let resolver = Ipv4Addr::new(1, 1, 1, 1);

    fixture
        .store
        .create_zone(&OPERATOR, ALPHA, &inner, ZONE_TTL)
        .await
        .expect("a zone inside the zone");

    let covered = format!("x.{inner}");
    let excepted = format!("f.{inner}");
    write_record(&fixture, ALPHA, &covered, RecordData::A(ALPHA_ADDRESS)).await;
    fixture
        .store
        .create_forward_name(&OPERATOR, ALPHA, &excepted, resolver)
        .await
        .expect("an exception carved out of the inner zone");

    // A row the outer zone alone covers is still what the refusal is
    // for, and it is asserted first so that the removal below is not
    // the vacuous case.
    let stranded = format!("y.{ZONE_SUFFIX}");
    let row = write_record(&fixture, ALPHA, &stranded, RecordData::A(ALPHA_ADDRESS)).await;

    let held = {
        let view = fixture.store.read().await.unwrap();
        view.zone(ALPHA, ZONE_SUFFIX).await.unwrap().unwrap()
    };
    let refusal = fixture
        .store
        .delete_zone(&OPERATOR, ALPHA, ZONE_SUFFIX, &held.cursor)
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, Error::Conflict { held_by, .. } if held_by.contains(&stranded)),
        "{refusal:?}"
    );

    fixture
        .store
        .delete_static_record(
            &OPERATOR,
            ALPHA,
            &stranded,
            &RecordData::A(ALPHA_ADDRESS),
            &row.cursor,
        )
        .await
        .expect("the row the outer zone alone covered goes");

    // And now the outer zone goes while both of the inner zone's rows
    // stay exactly where they were, still covered and still answered.
    fixture
        .store
        .delete_zone(&OPERATOR, ALPHA, ZONE_SUFFIX, &held.cursor)
        .await
        .expect("the outer zone, with the inner one still covering its rows");

    let view = fixture.store.read().await.unwrap();
    assert_eq!(
        view.static_records_named(ALPHA, &covered)
            .await
            .unwrap()
            .len(),
        1,
        "the record the inner zone covers"
    );
    assert!(
        view.forward_name(ALPHA, &excepted, resolver)
            .await
            .unwrap()
            .is_some(),
        "the exception the inner zone is excepted from"
    );
    assert_eq!(
        view.zones(ALPHA).await.unwrap().len(),
        1,
        "the inner zone alone"
    );
}

#[tokio::test]
async fn an_operators_alias_takes_a_label_a_client_would_otherwise_be_given() {
    let fixture = TwoNetworks::new("records-cname-label").await;
    publish(&fixture, ZONE_TTL).await;

    // The precedence between an operator's record and a projected name
    // is the read path's, and an alias is an operator's record. A label
    // an alias holds is a label a client is not told it has -- which is
    // the half of this a client can see, and the half that a test for
    // addresses alone would have got backwards, leaving the operator's
    // alias unanswered while the client kept the name.
    write_record(
        &fixture,
        ALPHA,
        CLIENT_NAME_IN_ZONE,
        RecordData::Cname(ALPHA_TARGET.to_owned()),
    )
    .await;

    let view = fixture.store.read().await.unwrap();
    let held = view
        .client_name_holder(ALPHA, "kettle")
        .await
        .unwrap()
        .expect("the label the alias holds");
    assert_eq!(held.origin, NameOrigin::StaticRecord);
    assert_eq!(
        held.records,
        vec![RecordData::Cname(ALPHA_TARGET.to_owned())]
    );

    // No address, which is the honest answer and not an empty one: the
    // name is held, and what holds it has no address in it.
    assert!(held.addresses().is_empty());

    // The other network's label is nobody's, the alias being the first
    // network's.
    assert!(
        view.client_name_holder(BETA, "kettle")
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_underscore_is_a_record_name_and_not_a_name_a_host_is_published_under() {
    let fixture = TwoNetworks::new("records-underscore").await;
    publish(&fixture, ZONE_TTL).await;

    // A record's owner name may hold an underscore in any label, which
    // RFC 2181 section 11 allows and the reference implementation was
    // measured agreeing with. Both of the shapes the household needs:
    // the challenge name at the zone's apex, and the same first label
    // under a host -- which is *not* beneath the first, being the same
    // label under a different parent.
    for name in ["_acme-challenge.lan", "_acme-challenge.host.lan"] {
        for network in [ALPHA, BETA] {
            write_record(
                &fixture,
                network,
                name,
                RecordData::Txt(vec![format!("token-for-{network}")]),
            )
            .await;
        }
    }

    // And a name that will be published as a host's own may not, per
    // RFC 1123 section 2.1: not the one a client asks for, and not the
    // one an operator writes on a binding. The binding's half was a
    // silent drop until this change -- accepted, stored, and skipped by
    // the read that publishes it -- so the refusal is the point of it.
    let mac = Selector::new(SelectorKind::Mac, "02:00:00:00:00:01").unwrap();
    let refusal = fixture
        .store
        .create_binding(&OPERATOR, ALPHA, &mac, ALPHA_ADDRESS, Some("kettle_1"))
        .await
        .unwrap_err();
    match &refusal {
        Error::Invalid { what, detail } => {
            assert_eq!(*what, "hostname");
            assert!(detail.contains("host's name"), "{detail}");
        }
        other => panic!("a binding took a hostname no zone would publish: {other:?}"),
    }

    // A hostname with a dot is refused by the same validator and for
    // the other half of its reason: the suffix is appended on the way
    // out, so a two-label hostname would be a binding placing itself
    // inside a zone of its choosing.
    assert!(
        fixture
            .store
            .create_binding(&OPERATOR, ALPHA, &mac, ALPHA_ADDRESS, Some("kettle.lan"))
            .await
            .is_err()
    );

    // And the name it would have been written as is accepted, so the
    // refusals above are about the shape and not about the write.
    fixture
        .store
        .create_binding(&OPERATOR, ALPHA, &mac, ALPHA_ADDRESS, Some("kettle-1"))
        .await
        .unwrap();

    // A client's own name takes the same rule on the read path, where
    // what arrives is a packet and the answer is nothing held rather
    // than a refusal.
    assert_eq!(crate::client_name("kettle-1"), Some("kettle-1".to_owned()));
    assert_eq!(crate::client_name("kettle_1"), None);
}

#[tokio::test]
async fn a_zone_a_record_and_a_resolver_are_in_the_history_and_the_digest() {
    let fixture = TwoNetworks::new("zones-history").await;
    publish(&fixture, ZONE_TTL).await;

    let view = fixture.store.read().await.unwrap();
    let before = view.digest(ALPHA).await.unwrap();
    let elsewhere = view.digest(BETA).await.unwrap();
    drop(view);

    write_record(&fixture, ALPHA, SHARED_NAME, RecordData::A(ALPHA_ADDRESS)).await;
    fixture
        .store
        .create_upstream_resolver(&OPERATOR, ALPHA, Ipv4Addr::new(192, 168, 1, 1))
        .await
        .unwrap();

    let view = fixture.store.read().await.unwrap();

    // The digest covers what an operator configured, and a zone, a
    // record and a resolver are all of them that: a mirror that had
    // missed a whole zone and was told its copy was still correct
    // would be worse off than one with no digest at all.
    assert_ne!(view.digest(ALPHA).await.unwrap(), before);
    assert_eq!(
        view.digest(BETA).await.unwrap(),
        elsewhere,
        "a change in one network does not move another's digest"
    );

    // And every one of the three is in the snapshot and in the
    // history, under the identity its own kind renders.
    let snapshot = view.snapshot(ALPHA).await.unwrap();
    let (events, _) = resumed(view.history(ALPHA, &start(&fixture)).await.unwrap());
    for (kind, id) in [
        (EventKind::Zone, ZONE_SUFFIX),
        (EventKind::StaticRecord, "printer.lan/a/10.0.0.5"),
        (EventKind::UpstreamResolver, "192.168.1.1"),
    ] {
        assert_eq!(occurrences(&snapshot.events, ALPHA, id), 1, "{kind:?}");
        assert_eq!(occurrences(&events, ALPHA, id), 1, "{kind:?}");
        assert!(
            snapshot
                .events
                .iter()
                .any(|event| event.kind == kind && event.resource_id == id),
            "no {kind:?} in the snapshot"
        );
    }

    // The other network's zone is not in this network's snapshot,
    // although both zones have the same suffix and so the same
    // identity inside their own networks.
    assert_eq!(occurrences(&snapshot.events, BETA, ZONE_SUFFIX), 0);
}

// ---------------------------------------------------------------------
// The name a client asks to be called.
//
// Three sources can supply one name -- a record an operator wrote, a
// binding's hostname, and what a client asked for -- and the
// precedence between them is applied where a name is read. Every test
// here does the same thing in both networks, because a name is the
// second axis of this store's central property: two networks may
// legitimately hold `kettle.lan`, pointing at different machines, and
// one network's answer reaching the other's client is a working
// connection to the wrong host.
//
// The collision rule is also this project's one deliberate divergence
// from the reference implementation, which was measured giving a
// contested name to the newest claimant
// (`dns-client-name-collision-dispossesses-the-incumbent`). The tests
// below are where "the incumbent keeps it" is asserted.
// ---------------------------------------------------------------------

/// The name both networks' clients ask to be called.
const CLIENT_NAME: &str = "kettle";
/// That name inside the zone both networks publish.
const CLIENT_NAME_IN_ZONE: &str = "kettle.lan";

/// Turn on client names in both networks, keeping the lease time each
/// of them already has.
///
/// Both, always: a test that turned the switch on in one network and
/// left the other alone would have quietly stopped comparing two
/// networks and started comparing two configurations.
async fn accept_client_names(fixture: &TwoNetworks) {
    for network in [ALPHA, BETA] {
        set_client_names(fixture, network, true).await;
    }
}

/// Set one network's switch, leaving its lease time as it stands.
async fn set_client_names(fixture: &TwoNetworks, network: &str, accept: bool) {
    let view = fixture.store.read().await.unwrap();
    let found = view
        .network(network)
        .await
        .unwrap()
        .expect("a network the fixture created");
    drop(view);

    fixture
        .store
        .update_network(
            &OPERATOR,
            network,
            &found.cursor,
            found.lease_seconds,
            accept,
        )
        .await
        .expect("the client-name switch");
}

/// Take a lease on a named address, asking to be called `name`.
async fn take_named(
    fixture: &TwoNetworks,
    network: &str,
    identity: &ClientIdentity,
    address: Ipv4Addr,
    name: Option<&str>,
) -> Lease {
    let (_, lease) = fixture
        .store
        .acquire_lease(&OPERATOR, network, identity, address, DAY, name)
        .await
        .unwrap_or_else(|error| panic!("a lease for {address} in {network}: {error}"));

    lease
}

/// What a network answers for the shared name, and from where.
async fn answered(fixture: &TwoNetworks, network: &str) -> Option<NameAnswer> {
    let view = fixture.store.read().await.unwrap();

    view.published_name(network, CLIENT_NAME_IN_ZONE)
        .await
        .unwrap()
}

/// Who holds the shared label in a network.
async fn holder(fixture: &TwoNetworks, network: &str) -> Option<NameAnswer> {
    let view = fixture.store.read().await.unwrap();

    view.client_name_holder(network, CLIENT_NAME).await.unwrap()
}

#[tokio::test]
async fn two_networks_accept_the_same_client_name_and_each_keeps_its_own() {
    let fixture = TwoNetworks::new("client-name-two-networks").await;
    publish(&fixture, ZONE_TTL).await;
    accept_client_names(&fixture).await;

    // One name, two networks, two clients, two addresses. The clients
    // even present the same hardware address, which is the other
    // collision this fixture exists for: the same MAC in two networks
    // is two unrelated machines.
    let alpha = take_named(
        &fixture,
        ALPHA,
        &client(SHARED_MAC),
        ALPHA_ADDRESS,
        Some(CLIENT_NAME),
    )
    .await;
    let beta = take_named(
        &fixture,
        BETA,
        &client(SHARED_MAC),
        BETA_ADDRESS,
        Some(CLIENT_NAME),
    )
    .await;

    assert_eq!(alpha.hostname.as_deref(), Some(CLIENT_NAME));
    assert_eq!(beta.hostname.as_deref(), Some(CLIENT_NAME));

    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        let found = answered(&fixture, network)
            .await
            .unwrap_or_else(|| panic!("{network} answers for {CLIENT_NAME_IN_ZONE}"));

        assert_eq!(found.network, network, "an answer names its own network");
        assert_eq!(found.name, CLIENT_NAME_IN_ZONE);
        assert_eq!(found.origin, NameOrigin::Lease);
        assert_eq!(
            found.addresses(),
            vec![address],
            "{network} answered with the other network's address"
        );
    }
}

#[tokio::test]
async fn between_two_leases_in_one_network_the_incumbent_keeps_the_name() {
    let fixture = TwoNetworks::new("client-name-incumbent").await;
    publish(&fixture, ZONE_TTL).await;
    accept_client_names(&fixture).await;

    // The incumbent first, in both networks, and then a second client
    // in each asking for the same name. The reference implementation
    // was measured handing the name to this second client and taking
    // it from the first, silently; what is asserted here is the
    // opposite.
    for (network, first, second) in [
        (ALPHA, ALPHA_ADDRESS, in_pool(11)),
        (BETA, BETA_ADDRESS, in_pool(12)),
    ] {
        take_named(
            &fixture,
            network,
            &client(MAC_ONE),
            first,
            Some(CLIENT_NAME),
        )
        .await;
        fixture.clock.advance(1);
        let newcomer = take_named(
            &fixture,
            network,
            &client(MAC_TWO),
            second,
            Some(CLIENT_NAME),
        )
        .await;

        // The newcomer's row records what it asked for -- that is what
        // the column is -- and the name it is answered with is the
        // incumbent's address.
        assert_eq!(newcomer.hostname.as_deref(), Some(CLIENT_NAME));

        let found = answered(&fixture, network)
            .await
            .expect("the name is answered");
        assert_eq!(found.origin, NameOrigin::Lease);
        assert_eq!(
            found.addresses(),
            vec![first],
            "{network} gave the name to the newcomer"
        );

        // And the loser has no name at all rather than a suffixed one:
        // nothing in this store answers for `kettle-2`, which would be
        // a fact invented about a machine.
        let view = fixture.store.read().await.unwrap();
        for invented in ["kettle-2.lan", "kettle2.lan"] {
            assert_eq!(
                view.published_name(network, invented).await.unwrap(),
                None,
                "{network} invented {invented}"
            );
        }
    }
}

#[tokio::test]
async fn a_binding_configured_after_a_lease_took_the_name_takes_the_name_back() {
    let fixture = TwoNetworks::new("client-name-binding-wins").await;
    publish(&fixture, ZONE_TTL).await;
    accept_client_names(&fixture).await;

    // The lease gets there first, in both networks, and is answered
    // with.
    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        take_named(
            &fixture,
            network,
            &client(MAC_ONE),
            address,
            Some(CLIENT_NAME),
        )
        .await;

        let found = answered(&fixture, network).await.expect("the lease's name");
        assert_eq!(found.origin, NameOrigin::Lease);
        assert_eq!(found.addresses(), vec![address]);
    }

    // Then an operator configures a binding with the same name, in
    // each network, for a different client and a different address.
    // No sweep runs, nothing is restarted, and no lease is revoked.
    for (network, reserved) in [(ALPHA, in_pool(21)), (BETA, in_pool(22))] {
        fixture
            .store
            .create_binding(
                &OPERATOR,
                network,
                &selector(SelectorKind::Mac, MAC_THREE),
                reserved,
                Some(CLIENT_NAME),
            )
            .await
            .expect("a binding carrying the name");
    }

    // The very next read answers from the binding, which is what
    // makes this the test that the precedence is on the read path: a
    // store that had settled the question when the lease was written
    // could not produce this answer without something walking the
    // lease table.
    for (network, reserved, leased) in [
        (ALPHA, in_pool(21), ALPHA_ADDRESS),
        (BETA, in_pool(22), BETA_ADDRESS),
    ] {
        let found = answered(&fixture, network)
            .await
            .expect("the binding's name");
        assert_eq!(found.origin, NameOrigin::Binding);
        assert_eq!(found.addresses(), vec![reserved]);

        // And the lease still holds its address and still records the
        // name it asked for: it lost the name, not its lease.
        let lease = read_lease(&fixture, network, leased)
            .await
            .expect("the lease is untouched");
        assert!(!lease.expired);
        assert_eq!(lease.hostname.as_deref(), Some(CLIENT_NAME));

        // Removing the binding gives the name back, by the same
        // reading and with nothing written to the lease.
        let view = fixture.store.read().await.unwrap();
        let binding = view
            .binding(network, &selector(SelectorKind::Mac, MAC_THREE))
            .await
            .unwrap()
            .expect("the binding just written");
        drop(view);
        fixture
            .store
            .delete_binding(
                &OPERATOR,
                network,
                &selector(SelectorKind::Mac, MAC_THREE),
                &binding.cursor,
            )
            .await
            .expect("the binding removed");

        let found = answered(&fixture, network).await.expect("the lease's name");
        assert_eq!(found.origin, NameOrigin::Lease);
        assert_eq!(found.addresses(), vec![leased]);
    }
}

#[tokio::test]
async fn a_record_an_operator_wrote_beats_a_binding_and_a_lease_for_one_name() {
    let fixture = TwoNetworks::new("client-name-record-wins").await;
    publish(&fixture, ZONE_TTL).await;
    accept_client_names(&fixture).await;

    for (network, address, reserved, configured) in [
        (ALPHA, ALPHA_ADDRESS, in_pool(31), in_pool(41)),
        (BETA, BETA_ADDRESS, in_pool(32), in_pool(42)),
    ] {
        take_named(
            &fixture,
            network,
            &client(MAC_ONE),
            address,
            Some(CLIENT_NAME),
        )
        .await;
        fixture
            .store
            .create_binding(
                &OPERATOR,
                network,
                &selector(SelectorKind::Mac, MAC_THREE),
                reserved,
                Some(CLIENT_NAME),
            )
            .await
            .expect("a binding carrying the name");
        write_record(
            &fixture,
            network,
            CLIENT_NAME_IN_ZONE,
            RecordData::A(configured),
        )
        .await;

        // All three hold the name and the operator's record is the
        // answer, in each network, with the address the operator
        // wrote.
        let found = answered(&fixture, network).await.expect("the record");
        assert_eq!(found.origin, NameOrigin::StaticRecord);
        assert_eq!(found.addresses(), vec![configured]);

        // Asked as a label -- which is the question the DHCPv4
        // front-end asks before it tells a client what it is called
        // -- the answer is the same record, so neither the binding's
        // client nor the lease's is told it holds the name.
        let held = holder(&fixture, network).await.expect("the record");
        assert_eq!(held.origin, NameOrigin::StaticRecord);
        assert_eq!(held.name, CLIENT_NAME);
    }
}

#[tokio::test]
async fn a_client_name_is_stored_and_answered_only_where_the_network_accepts_them() {
    let fixture = TwoNetworks::new("client-name-switch").await;
    publish(&fixture, ZONE_TTL).await;

    // Off, which is every network's default and what every network
    // written before the switch existed reads as.
    for network in [ALPHA, BETA] {
        let view = fixture.store.read().await.unwrap();
        let found = view.network(network).await.unwrap().expect("a network");
        assert!(
            !found.accept_client_names,
            "{network} accepts client names by default"
        );
    }

    // A lease written while it is off keeps its address and loses the
    // name, which is the same ruling a front-end makes about an
    // option whose value will not decode: the client is answered, and
    // the name is what it costs.
    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        let lease = take_named(
            &fixture,
            network,
            &client(MAC_ONE),
            address,
            Some(CLIENT_NAME),
        )
        .await;

        assert_eq!(lease.hostname, None);
        assert!(!lease.expired);
        assert_eq!(answered(&fixture, network).await, None);
    }

    // Turned on, the same client's renewal stores the name and the
    // network answers with it.
    accept_client_names(&fixture).await;
    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        fixture
            .store
            .renew_lease(
                &OPERATOR,
                network,
                address,
                &client(MAC_ONE),
                DAY,
                Some(CLIENT_NAME),
            )
            .await
            .expect("a renewal");

        let found = answered(&fixture, network).await.expect("the name");
        assert_eq!(found.addresses(), vec![address]);
    }

    // And turned off again, the name stored on the lease stops being
    // answered with, with nothing swept and no lease rewritten. An
    // operator who turns the switch off is asking for the names to
    // stop, and a switch that only governed the next write would
    // leave every name already taken in place with no way to remove
    // it but a revocation.
    for network in [ALPHA, BETA] {
        set_client_names(&fixture, network, false).await;

        assert_eq!(answered(&fixture, network).await, None);
        assert_eq!(holder(&fixture, network).await, None);
    }
}

#[tokio::test]
async fn a_renewal_that_asks_for_no_name_gives_up_the_one_it_had() {
    let fixture = TwoNetworks::new("client-name-renewal-clears").await;
    publish(&fixture, ZONE_TTL).await;
    accept_client_names(&fixture).await;

    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        take_named(
            &fixture,
            network,
            &client(MAC_ONE),
            address,
            Some(CLIENT_NAME),
        )
        .await;
        assert!(answered(&fixture, network).await.is_some());

        fixture
            .store
            .renew_lease(&OPERATOR, network, address, &client(MAC_ONE), DAY, None)
            .await
            .expect("a renewal with no name");

        let lease = read_lease(&fixture, network, address)
            .await
            .expect("the renewed lease");
        assert_eq!(lease.hostname, None);
        assert_eq!(answered(&fixture, network).await, None);
    }
}

#[tokio::test]
async fn a_lapsed_lease_gives_its_name_to_the_next_client_that_asks() {
    let fixture = TwoNetworks::new("client-name-lapsed").await;
    publish(&fixture, ZONE_TTL).await;
    accept_client_names(&fixture).await;

    // The incumbent takes a minute's lease and the newcomer a day's,
    // so that one of them can lapse under the other.
    let minute = 60;
    for (network, first, second) in [
        (ALPHA, ALPHA_ADDRESS, in_pool(51)),
        (BETA, BETA_ADDRESS, in_pool(52)),
    ] {
        fixture
            .store
            .acquire_lease(
                &OPERATOR,
                network,
                &client(MAC_ONE),
                first,
                minute,
                Some(CLIENT_NAME),
            )
            .await
            .expect("the incumbent's lease");
        take_named(
            &fixture,
            network,
            &client(MAC_TWO),
            second,
            Some(CLIENT_NAME),
        )
        .await;

        // While the first lease is live it holds the name.
        let found = answered(&fixture, network).await.expect("the name");
        assert_eq!(found.addresses(), vec![first]);
    }

    // The incumbent's lease lapses, and nothing sweeps it: the row is
    // still there, and the name is the newcomer's at the next read,
    // with no write of any kind in between. Only a live lease holds a
    // name, because answering from a lapsed one would publish an
    // address nothing holds -- and because a name held by a row
    // nothing holds would be out of the next client's reach until a
    // sweeper ran.
    fixture.clock.advance(minute);
    for (network, first, second) in [
        (ALPHA, ALPHA_ADDRESS, in_pool(51)),
        (BETA, BETA_ADDRESS, in_pool(52)),
    ] {
        assert!(
            read_lease(&fixture, network, first)
                .await
                .expect("the lapsed row is still there")
                .expired
        );

        let found = answered(&fixture, network).await.expect("the name");
        assert_eq!(found.addresses(), vec![second]);
    }
}

#[tokio::test]
async fn a_client_name_that_is_not_one_label_is_refused_by_the_store() {
    let fixture = TwoNetworks::new("client-name-refused").await;
    accept_client_names(&fixture).await;

    // Each of these is a write a front-end never makes: it drops a
    // name the grammar refuses and grants the lease anyway, which is
    // what keeps this error path out of a stranger's reach. What
    // reaches it is a consumer writing a lease through the store, and
    // it gets a sentence naming what was wrong.
    for value in [
        "me.lan",        // a dot, so a name in somebody's zone
        "lan.",          // the trailing dot of a name that is already whole
        "-kettle",       // a leading hyphen
        "kettle-",       // a trailing hyphen
        "kettle_two",    // an octet outside letters, digits and hyphens
        "kettle kettle", // a space, which a Windows host name may hold
        "wüste",         // not ASCII, so not what the wire would carry
    ] {
        let refusal = fixture
            .store
            .acquire_lease(
                &OPERATOR,
                ALPHA,
                &client(MAC_ONE),
                ALPHA_ADDRESS,
                DAY,
                Some(value),
            )
            .await
            .unwrap_err();

        match &refusal {
            Error::Invalid { what, detail } => {
                assert_eq!(*what, "client name", "{value:?}");
                assert!(
                    !detail.is_empty(),
                    "{value:?} was refused without saying why"
                );
            }
            other => panic!("{value:?} produced {other:?} rather than a refusal"),
        }

        // And nothing was written: a refused write leaves no lease
        // behind to be answered from.
        assert_eq!(read_lease(&fixture, ALPHA, ALPHA_ADDRESS).await, None);
    }

    // The longest name a label may be is taken, and one octet more is
    // refused, which is the boundary the DNS wire format sets rather
    // than one this store chose.
    let longest = "a".repeat(63);
    take_named(
        &fixture,
        ALPHA,
        &client(MAC_ONE),
        ALPHA_ADDRESS,
        Some(&longest),
    )
    .await;
    let refusal = fixture
        .store
        .acquire_lease(
            &OPERATOR,
            BETA,
            &client(MAC_ONE),
            BETA_ADDRESS,
            DAY,
            Some(&"a".repeat(64)),
        )
        .await
        .unwrap_err();
    assert!(matches!(refusal, Error::Invalid { .. }), "{refusal:?}");
}

#[tokio::test]
async fn a_client_name_is_answered_whatever_case_either_side_wrote_it_in() {
    let fixture = TwoNetworks::new("client-name-case").await;
    publish(&fixture, ZONE_TTL).await;
    accept_client_names(&fixture).await;

    // A DNS name is case-insensitive and a query arrives in whatever
    // case the sender chose, so the name is lowered on the way in and
    // the question is lowered before it is compared.
    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        let lease = take_named(&fixture, network, &client(MAC_ONE), address, Some("KeTTle")).await;
        assert_eq!(lease.hostname.as_deref(), Some(CLIENT_NAME));

        let view = fixture.store.read().await.unwrap();
        for asked in ["kettle.lan", "KETTLE.LAN", "Kettle.Lan."] {
            let found = view
                .published_name(network, asked)
                .await
                .unwrap()
                .unwrap_or_else(|| panic!("{network} answers {asked}"));
            assert_eq!(found.addresses(), vec![address]);
            assert_eq!(found.name, CLIENT_NAME_IN_ZONE, "the answer is canonical");
        }
    }
}

#[tokio::test]
async fn a_label_a_zone_derives_a_name_from_is_published_for_nobody() {
    // The reservation, from both sides and for both kinds of
    // projection. Every zone derives `ns.<suffix>` -- the host its
    // apex NS names, which the DNS front-end answers with the address
    // of the interface the query arrived on -- so a projection
    // published there is a resolver that follows the delegation and
    // arrives somewhere that is not the daemon. On a network that
    // accepts client names the label is asked for in an
    // unauthenticated DHCPv4 packet, which makes it the one collision
    // at that name a stranger can cause rather than an operator.
    //
    // Both directions, because the reverse is this precedence asked
    // from the other side: a front-end that held the name back
    // forwards and left the reverse alone would hand a client the
    // name in a PTR, which is the half of a takeover that reaches an
    // access-control list.
    let fixture = TwoNetworks::new("derived-label").await;
    publish(&fixture, ZONE_TTL).await;
    accept_client_names(&fixture).await;

    for (index, label) in crate::DERIVED_LABELS.iter().enumerate() {
        let in_zone = format!("{label}.lan");
        let leased = in_pool(20 + u8::try_from(index).unwrap());
        let reserved = in_pool(30 + u8::try_from(index).unwrap());
        let mac = format!("02:00:00:00:00:{:02x}", 20 + index);

        // A client asking for it in alpha, and an operator's binding
        // carrying it in beta: the two origins a projection has, one
        // per network, so neither answer can be the other network's.
        let lease = take_named(&fixture, ALPHA, &client(&mac), leased, Some(label)).await;
        let selector = Selector::new(SelectorKind::Mac, &mac).expect("a selector");
        fixture
            .store
            .create_binding(&OPERATOR, BETA, &selector, reserved, Some(label))
            .await
            .expect("a binding carrying the label");

        // The row records what was asked for. The reservation is a
        // reading of the rows and not a refusal of them, which is
        // what makes it reversible and what makes it apply to a zone
        // published after the row was written.
        assert_eq!(lease.hostname.as_deref(), Some(*label));

        for (network, address) in [(ALPHA, leased), (BETA, reserved)] {
            let view = fixture.store.read().await.unwrap();

            assert_eq!(
                view.published_name(network, &in_zone).await.unwrap(),
                None,
                "{network} publishes {in_zone} for a projection"
            );
            assert_eq!(
                view.client_name_holder(network, label).await.unwrap(),
                None,
                "{network} says somebody holds the label {label}"
            );
            assert_eq!(
                view.published_address(network, address).await.unwrap(),
                None,
                "{network} reverses {address} to a name it does not answer forwards"
            );
        }
    }

    // And the label beside it is published exactly as before, in both
    // networks, which is what says the reservation is these two
    // labels and not a client's name being dropped.
    let beside = take_named(
        &fixture,
        ALPHA,
        &client(SHARED_MAC),
        ALPHA_ADDRESS,
        Some(CLIENT_NAME),
    )
    .await;
    assert_eq!(beside.hostname.as_deref(), Some(CLIENT_NAME));
    let found = answered(&fixture, ALPHA)
        .await
        .expect("the label beside the reserved ones is published");
    assert_eq!(found.origin, NameOrigin::Lease);
    assert_eq!(found.addresses(), vec![ALPHA_ADDRESS]);
}

#[tokio::test]
async fn a_record_an_operator_wrote_at_a_derived_name_is_published() {
    // The direction that must stay published, asserted because the
    // reservation is written one label at a time and the natural
    // mistake is to reserve the whole name. A record at `ns.lan` is a
    // row an operator wrote under its own owner name, and the DNS
    // front-end yields to it: a record configured and never answered
    // from is the silent drop this project's premises start from.
    let fixture = TwoNetworks::new("derived-label-record").await;
    publish(&fixture, ZONE_TTL).await;

    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        fixture
            .store
            .create_static_record(
                &OPERATOR,
                network,
                &format!("{}.lan", crate::NAMESERVER_LABEL),
                &RecordData::A(address),
            )
            .await
            .expect("a record at the name the apex NS gives");

        let view = fixture.store.read().await.unwrap();
        let found = view
            .published_name(network, "ns.lan")
            .await
            .unwrap()
            .expect("the record an operator wrote is published");

        assert_eq!(found.origin, NameOrigin::StaticRecord);
        assert_eq!(found.addresses(), vec![address]);
    }
}

#[tokio::test]
async fn a_forwarded_name_that_is_no_name_is_nothing_held_rather_than_a_refusal() {
    // The asymmetry the other single-row reads have, applied to this
    // one: a caller asking whether the store holds a row is asking a
    // question that a name no row could carry answers with "no". The
    // two write paths keep the refusal, where an operator is standing
    // to be told what is wrong with what they typed.
    let fixture = TwoNetworks::new("forward-name-read").await;
    publish(&fixture, ZONE_TTL).await;
    let view = fixture.store.read().await.unwrap();

    for hostile in ["", ".", "..", "a..b", &"a".repeat(64), "kettle.lan-"] {
        assert_eq!(
            view.forward_name(ALPHA, hostile, Ipv4Addr::new(192, 168, 1, 2))
                .await
                .unwrap(),
            None,
            "{hostile:?}"
        );
    }

    // And the name a row does carry is still found, so the read above
    // answers nothing because of the name and not because this table
    // is never read.
    drop(view);
    fixture
        .store
        .create_forward_name(
            &OPERATOR,
            ALPHA,
            "printer.lan",
            Ipv4Addr::new(192, 168, 1, 2),
        )
        .await
        .expect("a forwarded name");
    let view = fixture.store.read().await.unwrap();
    let found = view
        .forward_name(ALPHA, "PRINTER.lan", Ipv4Addr::new(192, 168, 1, 2))
        .await
        .unwrap()
        .expect("the row, under the name in whatever case it was asked for");
    assert_eq!(found.name, "printer.lan");
}

#[tokio::test]
async fn a_name_outside_every_zone_and_a_name_that_is_not_one_are_answered_with_nothing() {
    let fixture = TwoNetworks::new("client-name-no-zone").await;
    accept_client_names(&fixture).await;

    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        take_named(
            &fixture,
            network,
            &client(MAC_ONE),
            address,
            Some(CLIENT_NAME),
        )
        .await;

        // No zone has been published, so there is no suffix to append
        // and nothing is answered -- while the label is still the
        // client's, which is what lets an acknowledgement echo a name
        // in a network that publishes no zone at all.
        let view = fixture.store.read().await.unwrap();
        assert_eq!(
            view.published_name(network, CLIENT_NAME_IN_ZONE)
                .await
                .unwrap(),
            None
        );
        let held = view
            .client_name_holder(network, CLIENT_NAME)
            .await
            .unwrap()
            .expect("the label is the client's");
        assert_eq!(held.origin, NameOrigin::Lease);
        assert_eq!(held.addresses(), vec![address]);

        // And a question that is not a name at all is answered with
        // nothing held rather than refused, because the question
        // comes off the wire.
        for hostile in ["", ".", "..", "a..b", "kettle_two.lan", &"a".repeat(64)] {
            assert_eq!(
                view.published_name(network, hostile).await.unwrap(),
                None,
                "{hostile:?}"
            );
            assert_eq!(
                view.client_name_holder(network, hostile).await.unwrap(),
                None,
                "{hostile:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_lease_carries_its_name_into_its_event_and_its_snapshot() {
    let fixture = TwoNetworks::new("client-name-events").await;
    accept_client_names(&fixture).await;

    take_named(
        &fixture,
        ALPHA,
        &client(MAC_ONE),
        ALPHA_ADDRESS,
        Some(CLIENT_NAME),
    )
    .await;

    // The event carries the whole post-state of the lease, the name
    // included, because a consumer applies an event as a complete
    // description and would otherwise have to read the lease again to
    // find out what the client is called.
    let connection = fixture.behind_the_store();
    let states: Vec<Option<String>> = lease_events(&connection)
        .into_iter()
        .map(|(_, _, _, state)| state)
        .collect();
    assert_eq!(states.len(), 1);
    let state = states[0].as_deref().expect("a lease event carries a state");
    assert!(
        state.contains(r#""hostname":"kettle""#),
        "the event does not carry the name: {state}"
    );

    // And the snapshot a consumer resyncs from says the same thing in
    // the same spelling, which is what makes a read and an event
    // comparable as text.
    let view = fixture.store.read().await.unwrap();
    let snapshot = view.snapshot(ALPHA).await.unwrap();
    let leases: Vec<&Event> = snapshot
        .events
        .iter()
        .filter(|event| event.kind == EventKind::Lease)
        .collect();
    assert_eq!(leases.len(), 1);
    let snapshot_state = leases[0]
        .state
        .as_deref()
        .expect("a lease in a snapshot carries its state");
    assert_eq!(snapshot_state, state);

    // The network's own state carries the switch, as a boolean rather
    // than as the integer the column holds: a consumer parses this
    // into a typed structure and a 0 where it expects a boolean is an
    // event it refuses.
    let network_states: Vec<Option<String>> = events(&connection)
        .into_iter()
        .filter(|(_, network, kind, _, _, _)| network == ALPHA && kind == "network")
        .map(|(_, _, _, _, state, _)| state)
        .collect();
    let latest = network_states
        .last()
        .expect("a network event")
        .as_deref()
        .expect("a network event carries a state");
    assert!(
        latest.contains(r#""accept_client_names":true"#),
        "the switch is not in the network's state: {latest}"
    );
}

// ---------------------------------------------------------------------
// The names a network answers for an address.
//
// The reverse probe, which is the forward one asked from the other
// side. Every test here holds the same address in both networks under
// different names, which is the collision an index on a record's data
// or on a binding's address alone would answer with whichever row the
// engine reached first.
// ---------------------------------------------------------------------

/// What a network answers for an address, and from where.
async fn reversed(fixture: &TwoNetworks, network: &str, address: Ipv4Addr) -> Option<NameAnswer> {
    let view = fixture.store.read().await.unwrap();

    view.published_address(network, address).await.unwrap()
}

#[tokio::test]
async fn an_address_reverses_to_the_name_of_the_network_it_was_asked_in() {
    let fixture = TwoNetworks::new("reverse-two-networks").await;
    publish(&fixture, ZONE_TTL).await;

    // One address, in both networks, under two different names. The
    // address is the same because two networks legitimately use one
    // address, and the names differ so that an answer says which
    // network it came out of.
    write_record(&fixture, ALPHA, SHARED_NAME, RecordData::A(ALPHA_ADDRESS)).await;
    write_record(&fixture, BETA, "kettle.lan", RecordData::A(ALPHA_ADDRESS)).await;

    for (network, expected) in [(ALPHA, SHARED_NAME), (BETA, "kettle.lan")] {
        let found = reversed(&fixture, network, ALPHA_ADDRESS)
            .await
            .unwrap_or_else(|| panic!("{network} answers for the address"));

        assert_eq!(found.name, expected);
        assert_eq!(found.network, network);
        assert_eq!(found.origin, NameOrigin::StaticRecord);

        // The forward answer comes back with it, which is what makes
        // this one probe rather than two rules: the addresses in the
        // answer are the addresses the *name* answers with.
        assert_eq!(found.addresses(), vec![ALPHA_ADDRESS]);
    }

    // And an address neither network holds is nobody's rather than the
    // other network's.
    for network in [ALPHA, BETA] {
        assert_eq!(reversed(&fixture, network, BETA_ADDRESS).await, None);
    }
}

#[tokio::test]
async fn a_reservations_address_reverses_to_the_name_an_operator_gave_it() {
    // The gap the index in `0012_reverse_names.sql` closes. A binding
    // is keyed by its selector, so before that index there was no way
    // to reach one by address at all -- and a reservation whose whole
    // purpose is a fixed address and a name has to answer that
    // address's reverse with that name.
    let fixture = TwoNetworks::new("reverse-binding").await;
    publish(&fixture, ZONE_TTL).await;

    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        fixture
            .store
            .create_binding(
                &OPERATOR,
                network,
                &selector(SelectorKind::Mac, MAC_ONE),
                address,
                Some(CLIENT_NAME),
            )
            .await
            .expect("a reservation carrying a name");
    }

    for (network, address, other) in [
        (ALPHA, ALPHA_ADDRESS, BETA_ADDRESS),
        (BETA, BETA_ADDRESS, ALPHA_ADDRESS),
    ] {
        let found = reversed(&fixture, network, address)
            .await
            .expect("the reservation's name");
        assert_eq!(found.name, CLIENT_NAME_IN_ZONE);
        assert_eq!(found.origin, NameOrigin::Binding);
        assert_eq!(found.addresses(), vec![address]);

        // The other network's reservation is on the other address, and
        // this network does not answer for it.
        assert_eq!(reversed(&fixture, network, other).await, None);
    }
}

#[tokio::test]
async fn a_leased_address_reverses_to_the_name_the_client_asked_for() {
    let fixture = TwoNetworks::new("reverse-lease").await;
    publish(&fixture, ZONE_TTL).await;
    accept_client_names(&fixture).await;

    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        take_named(
            &fixture,
            network,
            &client(MAC_ONE),
            address,
            Some(CLIENT_NAME),
        )
        .await;

        let found = reversed(&fixture, network, address)
            .await
            .expect("the client's own name");
        assert_eq!(found.name, CLIENT_NAME_IN_ZONE);
        assert_eq!(found.origin, NameOrigin::Lease);
        assert_eq!(found.addresses(), vec![address]);
    }

    // The lease lapses, and with it the name: a row nothing holds the
    // address under publishes neither direction, with nothing swept.
    fixture.clock.advance(DAY + 1);
    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        assert_eq!(reversed(&fixture, network, address).await, None);
    }
}

#[tokio::test]
async fn a_leased_address_does_not_reverse_where_its_network_refuses_client_names() {
    // The switch is read on this path too, which follows from the
    // reverse probe being the forward one: a name the network does not
    // publish has no reverse either, and turning the switch off stops
    // both directions without a sweep.
    let fixture = TwoNetworks::new("reverse-lease-refused").await;
    publish(&fixture, ZONE_TTL).await;
    accept_client_names(&fixture).await;

    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        take_named(
            &fixture,
            network,
            &client(MAC_ONE),
            address,
            Some(CLIENT_NAME),
        )
        .await;
        assert!(reversed(&fixture, network, address).await.is_some());
    }

    set_client_names(&fixture, ALPHA, false).await;

    assert_eq!(reversed(&fixture, ALPHA, ALPHA_ADDRESS).await, None);
    assert!(
        reversed(&fixture, BETA, BETA_ADDRESS).await.is_some(),
        "the other network's switch was not touched"
    );
}

#[tokio::test]
async fn an_address_reverses_to_the_name_the_forward_probe_would_answer_with() {
    // The property that makes one rule asked twice worth more than two
    // rules. The lease holds the address and asked for the name; an
    // operator's record then takes the name, for a different address.
    // The reverse of the leased address must not go on answering with a
    // name that now belongs to another machine.
    let fixture = TwoNetworks::new("reverse-precedence").await;
    publish(&fixture, ZONE_TTL).await;
    accept_client_names(&fixture).await;

    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        take_named(
            &fixture,
            network,
            &client(MAC_ONE),
            address,
            Some(CLIENT_NAME),
        )
        .await;
    }

    for (network, elsewhere) in [(ALPHA, in_pool(31)), (BETA, in_pool(32))] {
        write_record(
            &fixture,
            network,
            CLIENT_NAME_IN_ZONE,
            RecordData::A(elsewhere),
        )
        .await;
    }

    for (network, leased, elsewhere) in [
        (ALPHA, ALPHA_ADDRESS, in_pool(31)),
        (BETA, BETA_ADDRESS, in_pool(32)),
    ] {
        // The leased address has no name any more, because the name it
        // asked for is the operator's.
        assert_eq!(reversed(&fixture, network, leased).await, None);

        // And the address the operator wrote reverses to it.
        let found = reversed(&fixture, network, elsewhere)
            .await
            .expect("the operator's record");
        assert_eq!(found.name, CLIENT_NAME_IN_ZONE);
        assert_eq!(found.origin, NameOrigin::StaticRecord);
    }
}

#[tokio::test]
async fn an_address_in_a_network_with_no_zone_reverses_to_nothing() {
    // A label is published under a zone's suffix, so a network with no
    // zone publishes no name at all -- in either direction -- while the
    // label is still the client's. The same asymmetry the forward probe
    // has, reached from the other side.
    let fixture = TwoNetworks::new("reverse-no-zone").await;
    accept_client_names(&fixture).await;

    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        take_named(
            &fixture,
            network,
            &client(MAC_ONE),
            address,
            Some(CLIENT_NAME),
        )
        .await;

        assert_eq!(reversed(&fixture, network, address).await, None);
        assert!(
            holder(&fixture, network).await.is_some(),
            "the label is still the client's"
        );
    }
}

#[tokio::test]
async fn a_label_published_in_two_zones_reverses_to_the_deeper_one() {
    // One network, two zones, one of them inside the other, and a
    // reservation whose label is published under both. Both answers are
    // true, so the probe gives the more specific one -- the same "most
    // specific wins" order a query name is routed to a zone by, and
    // deterministic rather than whichever row came back first.
    let fixture = TwoNetworks::new("reverse-nested-zones").await;
    publish(&fixture, ZONE_TTL).await;

    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        fixture
            .store
            .create_zone(&OPERATOR, network, "guest.lan", ZONE_TTL)
            .await
            .expect("a zone inside the other");
        fixture
            .store
            .create_binding(
                &OPERATOR,
                network,
                &selector(SelectorKind::Mac, MAC_ONE),
                address,
                Some(CLIENT_NAME),
            )
            .await
            .expect("a reservation carrying a name");
    }

    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        let found = reversed(&fixture, network, address)
            .await
            .expect("the reservation's name");
        assert_eq!(found.name, "kettle.guest.lan");

        // And the shallower name is a true forward answer too, which is
        // what makes the choice above a choice rather than the only
        // answer there was.
        let view = fixture.store.read().await.unwrap();
        let shallow = view
            .published_name(network, CLIENT_NAME_IN_ZONE)
            .await
            .unwrap()
            .expect("the label is published under both zones");
        assert_eq!(shallow.addresses(), vec![address]);
    }
}

#[tokio::test]
async fn the_reverse_read_of_a_reservation_uses_the_index_and_not_a_table_walk() {
    // The migration's own claim, put to the engine. An index exists
    // whether or not anything uses it, so the thing worth asserting is
    // that the planner chooses it for the statement the datapath runs
    // -- and the statement here is that statement rather than a retyped
    // copy of it. Without this, a reverse query would walk every
    // binding in the network.
    let fixture = TwoNetworks::new("reverse-index-plan").await;
    let connection = fixture.behind_the_store();

    let plan: String = connection
        .query_row(
            &format!("EXPLAIN QUERY PLAN {}", crate::ops::BINDING_NAMES_AT),
            rusqlite::params![ALPHA, 0],
            |row| row.get(3),
        )
        .expect("a query plan");

    assert!(
        plan.contains("binding_by_address"),
        "the reverse read of a binding is planned as {plan}"
    );
}

// ---------------------------------------------------------------------
// The option values a network answers with.
//
// Every test here configures the same code in both of the fixture's
// networks with different values, which is the shape this store's
// central property needs: two networks legitimately advertise
// different routers and different resolvers over the same addresses,
// and one network's option value reaching the other's client is a host
// sending its traffic to somebody else's gateway.
//
// A value arrives as the text an operator wrote and is parsed here,
// according to its code, so most of these tests are about what is
// refused. That is deliberate and it is the whole of what this table
// buys: the function that writes an answer's bytes is infallible, so
// everything it could not have written has to be refused where an
// operator is standing.
// ---------------------------------------------------------------------

/// The resolvers the first network advertises -- neither of them its
/// own address, which is the configuration the derived answer cannot
/// express.
const ALPHA_RESOLVERS: &str = "192.168.1.8,192.168.1.9";
/// The one the second network advertises, so that a value read out of
/// the wrong network is a failed comparison rather than a thing a
/// reader has to notice.
const BETA_RESOLVERS: &str = "192.168.2.8";

/// The search list the home LAN really carries, with both names
/// written out.
const SEARCH_LIST: &str = "home.stillhq.com,stillhq.com";

/// The default route the home LAN really carries: a prefix of zero,
/// which contributes no destination octets at all.
const DEFAULT_ROUTE: &str = "0,0.0.0.0,192.168.1.3";

/// Configure a code and read back what the network now holds for it.
async fn set_option(
    fixture: &TwoNetworks,
    network: &str,
    code: DhcpOptionCode,
    value: &str,
) -> DhcpOption {
    fixture
        .store
        .set_dhcp_option(&OPERATOR, network, code, value, None)
        .await
        .unwrap_or_else(|error| panic!("the option {code} in {network}: {error}"));

    held_option(fixture, network, code)
        .await
        .expect("the value that was just configured")
}

/// What a network holds for one code, read through the collection,
/// which is the only read this resource has.
async fn held_option(
    fixture: &TwoNetworks,
    network: &str,
    code: DhcpOptionCode,
) -> Option<DhcpOption> {
    let view = fixture.store.read().await.unwrap();

    view.dhcp_options(network)
        .await
        .unwrap()
        .into_iter()
        .find(|option| option.code == code)
}

#[tokio::test]
async fn two_networks_answer_the_same_code_with_their_own_value() {
    let fixture = TwoNetworks::new("options-two-networks").await;

    // A network with nothing configured answers every code as the
    // front-end derives it, and the absence of these rows is the whole
    // of that configuration rather than a flag beside it.
    let view = fixture.store.read().await.unwrap();
    for network in [ALPHA, BETA] {
        assert!(view.dhcp_options(network).await.unwrap().is_empty());
    }
    drop(view);

    let configured = [(ALPHA, ALPHA_RESOLVERS), (BETA, BETA_RESOLVERS)];
    for (network, value) in configured {
        let option = set_option(&fixture, network, DhcpOptionCode::DomainNameServer, value).await;

        assert_eq!(option.network, network);
        assert_eq!(option.code, DhcpOptionCode::DomainNameServer);
        assert_eq!(option.value.rendered(), value);
        assert_eq!(option.written_by, OPERATOR.as_recorded());
    }

    // And each network reads back its own and only its own, which is
    // what one network's value reaching the other's client would look
    // like here.
    let view = fixture.store.read().await.unwrap();
    for (network, value) in configured {
        let held = view.dhcp_options(network).await.unwrap();

        assert_eq!(held.len(), 1, "one configured code in {network}");
        assert_eq!(held[0].value.rendered(), value, "in {network}");
        assert_eq!(
            held[0].value,
            DhcpOptionValue::Addresses(
                value
                    .split(',')
                    .map(|address| address.parse().unwrap())
                    .collect()
            ),
            "in {network}"
        );
    }
}

#[tokio::test]
async fn a_configured_code_is_changed_rather_than_configured_twice() {
    let fixture = TwoNetworks::new("options-change").await;

    for (network, value) in [(ALPHA, ALPHA_RESOLVERS), (BETA, BETA_RESOLVERS)] {
        let first = set_option(&fixture, network, DhcpOptionCode::DomainNameServer, value).await;

        // A second write with no position is a conflict naming the
        // value that is already there, rather than an overwrite: a
        // caller that had not read the network is told rather than
        // silently replacing somebody else's answer.
        let refusal = fixture
            .store
            .set_dhcp_option(
                &OPERATOR,
                network,
                DhcpOptionCode::DomainNameServer,
                "10.0.0.1",
                None,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&refusal, Error::Conflict { kind, id, held_by }
                     if *kind == "DHCP option" && id == "6" && held_by.contains(value)),
            "{refusal:?}"
        );

        // From the position it was read at, the value changes -- and
        // the code keeps answering throughout, which a removal and a
        // write would not.
        fixture
            .store
            .set_dhcp_option(
                &OPERATOR,
                network,
                DhcpOptionCode::DomainNameServer,
                "10.0.0.1",
                Some(&first.cursor),
            )
            .await
            .expect("a change from the position it was read at");

        let changed = held_option(&fixture, network, DhcpOptionCode::DomainNameServer)
            .await
            .expect("the value after the change");
        assert_eq!(changed.value.rendered(), "10.0.0.1");
        assert_ne!(changed.cursor, first.cursor);

        // And the stale position is refused, which is the whole reason
        // the position is a parameter.
        let refusal = fixture
            .store
            .set_dhcp_option(
                &OPERATOR,
                network,
                DhcpOptionCode::DomainNameServer,
                "10.0.0.2",
                Some(&first.cursor),
            )
            .await
            .unwrap_err();
        assert!(matches!(refusal, Error::Changed { .. }), "{refusal:?}");

        // A position for a code with no value is not found rather than
        // written: the caller read something this network does not
        // have.
        let refusal = fixture
            .store
            .set_dhcp_option(
                &OPERATOR,
                network,
                DhcpOptionCode::Router,
                "10.0.0.3",
                Some(&changed.cursor),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&refusal, Error::NotFound { kind, .. } if *kind == "DHCP option"),
            "{refusal:?}"
        );
    }
}

#[tokio::test]
async fn removing_a_value_leaves_the_code_to_the_front_end_in_one_network_only() {
    let fixture = TwoNetworks::new("options-remove").await;

    let mut held = Vec::new();
    for (network, value) in [(ALPHA, ALPHA_RESOLVERS), (BETA, BETA_RESOLVERS)] {
        held.push(set_option(&fixture, network, DhcpOptionCode::DomainNameServer, value).await);
    }

    // Removed in one network, which leaves that code to whatever the
    // front-end derives -- and leaves the other network's value
    // exactly where it was.
    let alpha = &held[0];
    fixture
        .store
        .delete_dhcp_option(
            &OPERATOR,
            ALPHA,
            DhcpOptionCode::DomainNameServer,
            &alpha.cursor,
        )
        .await
        .expect("the removal of a configured value");

    let view = fixture.store.read().await.unwrap();
    assert!(view.dhcp_options(ALPHA).await.unwrap().is_empty());
    assert_eq!(
        view.dhcp_options(BETA)
            .await
            .unwrap()
            .into_iter()
            .map(|option| option.value.rendered())
            .collect::<Vec<String>>(),
        vec![BETA_RESOLVERS.to_owned()]
    );
    drop(view);

    // And the same removal again is not found rather than quietly
    // doing nothing.
    let refusal = fixture
        .store
        .delete_dhcp_option(
            &OPERATOR,
            ALPHA,
            DhcpOptionCode::DomainNameServer,
            &alpha.cursor,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&refusal, Error::NotFound { kind, .. } if *kind == "DHCP option"),
        "{refusal:?}"
    );

    // A removal of the other network's value from the position this
    // one was read at is refused too, which is the position doing its
    // work across networks rather than within one.
    let refusal = fixture
        .store
        .delete_dhcp_option(
            &OPERATOR,
            BETA,
            DhcpOptionCode::DomainNameServer,
            &alpha.cursor,
        )
        .await
        .unwrap_err();
    assert!(matches!(refusal, Error::Changed { .. }), "{refusal:?}");
}

#[tokio::test]
async fn a_value_is_stored_in_one_rendering_however_it_was_written() {
    let fixture = TwoNetworks::new("options-canonical").await;

    // Each of these is written twice over, in a spelling a person
    // would use and in the one the store keeps. The column's equality
    // is what makes a value one configuration rather than two, so a
    // value that went in with spaces, upper case or a trailing dot has
    // to come back as the one rendering of itself.
    let written = [
        (
            DhcpOptionCode::DomainNameServer,
            " 192.168.1.8 ,  192.168.1.9 ",
            "192.168.1.8,192.168.1.9",
        ),
        (
            DhcpOptionCode::DomainSearch,
            "Home.StillHQ.com., stillhq.com.",
            SEARCH_LIST,
        ),
        (
            DhcpOptionCode::ClasslessStaticRoute,
            "0, 0.0.0.0, 192.168.1.3 ; 24, 10.0.0.0, 192.168.1.4",
            "0,0.0.0.0,192.168.1.3;24,10.0.0.0,192.168.1.4",
        ),
    ];

    for network in [ALPHA, BETA] {
        for (code, typed, canonical) in written {
            let option = set_option(&fixture, network, code, typed).await;

            assert_eq!(option.value.rendered(), canonical, "{code} in {network}");
        }
    }

    // And the canonical form of a value is itself, which is what
    // "canonical" has to mean for the column's equality to be sound.
    for network in [ALPHA, BETA] {
        for (code, _, canonical) in written {
            let held = held_option(&fixture, network, code)
                .await
                .expect("a configured value");

            fixture
                .store
                .set_dhcp_option(&OPERATOR, network, code, canonical, Some(&held.cursor))
                .await
                .expect("the canonical form of a value it already holds");

            assert_eq!(
                held_option(&fixture, network, code)
                    .await
                    .expect("a configured value")
                    .value
                    .rendered(),
                canonical,
                "{code} in {network}"
            );
        }
    }
}

#[tokio::test]
async fn every_code_refuses_a_value_it_could_not_encode() {
    let fixture = TwoNetworks::new("options-refused").await;

    // One refusal per code, because the parsing is per code and a
    // table that took a value under one code and refused it under
    // another would be a value configured and never written into an
    // answer. Each refusal names the code and says what was wrong,
    // which is what an operator reading it has to act on.
    let refused = [
        (DhcpOptionCode::Router, "192.168.1", "not an IPv4 address"),
        (DhcpOptionCode::TimeServer, "", "empty"),
        (
            DhcpOptionCode::DomainNameServer,
            "192.168.1.8,,192.168.1.9",
            "empty entry",
        ),
        (DhcpOptionCode::NtpServer, "ntp.lan", "not an IPv4 address"),
        (
            DhcpOptionCode::NetbiosNameServer,
            "192.168.1.8;192.168.1.9",
            "not an IPv4 address",
        ),
        (
            DhcpOptionCode::DomainSearch,
            "home.stillhq.com,192.168.1.8/24",
            "letters, digits",
        ),
        (
            DhcpOptionCode::ClasslessStaticRoute,
            "0.0.0.0/0,192.168.1.3",
            "prefix length, a destination and a router",
        ),
    ];

    for network in [ALPHA, BETA] {
        for (code, value, says) in refused {
            let refusal = fixture
                .store
                .set_dhcp_option(&OPERATOR, network, code, value, None)
                .await
                .unwrap_err();

            assert!(
                matches!(&refusal, Error::Invalid { what, .. } if *what == "DHCP option value"),
                "{code} in {network}: {refusal:?}"
            );

            let message = refusal.to_string();
            assert!(
                message.contains(code.as_str()) && message.contains(says),
                "{code} in {network} was refused as {message}"
            );
        }

        // And nothing was written for any of them. A refused write
        // emits no event either, the event and the row being one
        // transaction, which the history assertion below is about.
        let view = fixture.store.read().await.unwrap();
        assert!(view.dhcp_options(network).await.unwrap().is_empty());
    }
}

#[tokio::test]
async fn the_bounds_of_an_option_value_are_refused_one_octet_past_what_fits() {
    let fixture = TwoNetworks::new("options-bounds").await;

    // Each of these is the largest value its shape can carry and the
    // smallest one it cannot, so what is asserted is the boundary
    // rather than that something somewhere is refused. The length is
    // the option's value alone: the code and the length octet are not
    // in it, and the length travels in one octet, so 255 is the last
    // value the format can describe.
    let sixty_three = (1..=63)
        .map(|last| format!("10.0.0.{last}"))
        .collect::<Vec<String>>()
        .join(",");
    let sixty_four = format!("{sixty_three},10.0.1.1");

    // A label of sixty-three octets is the longest a name can hold,
    // the two high bits of a length octet being reserved for the
    // compression pointer.
    let longest_label = "a".repeat(63);
    let too_long_label = "a".repeat(64);

    // A name of two hundred and fifty-five octets on the wire is the
    // longest there is, and it is also the longest a search list can
    // be, so the two bounds meet at one value here. Four labels, each
    // costing its own length octet, so the text is four characters
    // shorter than the octets it occupies: 63, 63, 62 and 62 make
    // 250 characters and 255 octets.
    let name_of = |labels: [usize; 4]| {
        labels
            .iter()
            .map(|label| "a".repeat(*label))
            .collect::<Vec<String>>()
            .join(".")
    };
    let longest_name = name_of([63, 63, 62, 62]);
    let over_long_name = name_of([63, 63, 63, 62]);

    let accepted = [
        (DhcpOptionCode::DomainNameServer, sixty_three.clone(), 252),
        (DhcpOptionCode::DomainSearch, longest_label.clone(), 65),
        (DhcpOptionCode::DomainSearch, longest_name.clone(), 255),
        (
            DhcpOptionCode::ClasslessStaticRoute,
            DEFAULT_ROUTE.to_owned(),
            5,
        ),
        (
            DhcpOptionCode::ClasslessStaticRoute,
            "32,10.0.0.1,192.168.1.3".to_owned(),
            9,
        ),
    ];

    for network in [ALPHA, BETA] {
        for (code, value, octets) in &accepted {
            let held = held_option(&fixture, network, *code).await;
            let expected = held.as_ref().map(|option| option.cursor.clone());

            fixture
                .store
                .set_dhcp_option(&OPERATOR, network, *code, value, expected.as_ref())
                .await
                .unwrap_or_else(|error| panic!("{octets} octets under {code}: {error}"));

            assert_eq!(
                held_option(&fixture, network, *code)
                    .await
                    .expect("the value just configured")
                    .value
                    .encoded_len(),
                *octets,
                "{code} in {network}"
            );
        }
    }

    // And one octet past each of them, refused. The prefix length and
    // the host bits are in the same list because they are the other
    // two bounds the wire format imposes rather than this store's
    // opinion: a prefix longer than the address has nothing to
    // describe, and a destination's bits below its prefix have nowhere
    // to travel.
    let refused = [
        (DhcpOptionCode::DomainNameServer, sixty_four, "256 octets"),
        (
            DhcpOptionCode::DomainSearch,
            format!("{too_long_label}.lan"),
            "cannot exceed 63",
        ),
        (
            DhcpOptionCode::DomainSearch,
            over_long_name,
            "cannot exceed 255",
        ),
        (
            DhcpOptionCode::DomainSearch,
            format!("{longest_name},lan"),
            "260 octets",
        ),
        (
            DhcpOptionCode::ClasslessStaticRoute,
            "33,10.0.0.0,192.168.1.3".to_owned(),
            "longer than the 32 bits",
        ),
        (
            DhcpOptionCode::ClasslessStaticRoute,
            "24,10.0.0.1,192.168.1.3".to_owned(),
            "bits set below its /24",
        ),
    ];

    for network in [ALPHA, BETA] {
        for (code, value, says) in &refused {
            let held = held_option(&fixture, network, *code).await;
            let expected = held.as_ref().map(|option| option.cursor.clone());

            let refusal = fixture
                .store
                .set_dhcp_option(&OPERATOR, network, *code, value, expected.as_ref())
                .await
                .unwrap_err();

            let message = refusal.to_string();
            assert!(
                matches!(&refusal, Error::Invalid { what, .. } if *what == "DHCP option value")
                    && message.contains(says),
                "{code} in {network} was refused as {message}"
            );

            // And the value the network was already answering with is
            // untouched, which is what makes a refused change safe to
            // retry rather than a configuration half applied.
            assert_eq!(
                held_option(&fixture, network, *code)
                    .await
                    .map(|option| option.value.rendered()),
                held.map(|option| option.value.rendered()),
                "{code} in {network}"
            );
        }
    }
}

#[test]
fn the_octets_a_value_is_refused_at_are_the_octets_the_wire_format_writes() {
    // The arithmetic the 255-octet refusal is made against, against
    // the figures the specifications give, so that the number the
    // store refuses at is checkable without an encoder. The encoder
    // lands in a later commit and has to agree with this: it may write
    // *fewer* octets than these for a search list, because a name may
    // point at a suffix already written, and it may never write more.
    //
    // The home LAN's real values, which are the ones worth pinning:
    // its two search domains and its default route.
    let search = DhcpOptionValue::Names(vec![
        "home.stillhq.com".to_owned(),
        "stillhq.com".to_owned(),
    ]);
    // Eighteen octets for the first name -- a length octet and four
    // for `home`, one and seven for `stillhq`, one and three for
    // `com`, and the root's zero -- and thirteen for the second.
    assert_eq!(search.encoded_len(), 31);

    // Five for the default route: one prefix-length octet, no
    // destination octets at all, and four of router. The reference
    // implementation was measured writing exactly this, and a /0 that
    // wrote four octets of zero would be the shape most likely to be
    // got wrong.
    let default_route = DhcpOptionValue::Routes(vec![ClasslessRoute {
        prefix_length: 0,
        destination: Ipv4Addr::UNSPECIFIED,
        router: Ipv4Addr::new(192, 168, 1, 3),
    }]);
    assert_eq!(default_route.encoded_len(), 5);
    assert_eq!(default_route.rendered(), DEFAULT_ROUTE);

    // And a /25, whose significant octets round up to four, so that
    // the rounding is asserted rather than assumed from the two cases
    // either side of it.
    let host_route = DhcpOptionValue::Routes(vec![ClasslessRoute {
        prefix_length: 25,
        destination: Ipv4Addr::new(10, 0, 0, 128),
        router: Ipv4Addr::new(192, 168, 1, 4),
    }]);
    assert_eq!(host_route.encoded_len(), 9);

    // Four octets per address, which is what every one of the five
    // list-of-addresses codes says in the same words.
    let resolvers = DhcpOptionValue::Addresses(vec![
        Ipv4Addr::new(192, 168, 1, 8),
        Ipv4Addr::new(192, 168, 1, 9),
    ]);
    assert_eq!(resolvers.encoded_len(), 8);
    assert_eq!(resolvers.rendered(), ALPHA_RESOLVERS);
}

#[tokio::test]
async fn the_table_takes_every_code_the_code_knows() {
    let fixture = TwoNetworks::new("options-codes").await;

    // The constrained column and the enum are two lists of the same
    // thing, and this is what notices if they come apart. Written with
    // the engine directly, because the point is the constraint rather
    // than the interface: a code the code knows and the table refuses
    // is a value an operator could configure through a build that then
    // could not store it.
    let connection = fixture.behind_the_store();
    for code in DhcpOptionCode::ALL {
        for network in [ALPHA, BETA] {
            connection
                .execute(
                    "INSERT INTO dhcp_option
                         (network, code, value, cursor_seq, written_by)
                     VALUES (?1, ?2, '10.0.0.5', 0, 'peer:0')",
                    rusqlite::params![network, code.number()],
                )
                .unwrap_or_else(|error| {
                    panic!("the table refused the code {code} in {network}: {error}")
                });
        }
    }

    // And a code the code does not know is refused by the table, which
    // is the other half: the list is a list and not a comment. 249 is
    // the one worth naming -- Microsoft's spelling of the classless
    // static routes, defined in the configuration this daemon replaces
    // and never set in it.
    let refusal = connection
        .execute(
            "INSERT INTO dhcp_option
                 (network, code, value, cursor_seq, written_by)
             VALUES (?1, 249, '0,0.0.0.0,192.168.1.3', 0, 'peer:0')",
            rusqlite::params![ALPHA],
        )
        .unwrap_err();

    match refusal {
        rusqlite::Error::SqliteFailure(failure, _) => {
            assert_eq!(failure.code, ErrorCode::ConstraintViolation);
        }
        other => panic!("the database accepted a code nothing encodes: {other:?}"),
    }
}

#[tokio::test]
async fn a_configured_value_is_in_the_history_and_the_digest() {
    let fixture = TwoNetworks::new("options-history").await;

    let view = fixture.store.read().await.unwrap();
    let before = view.digest(ALPHA).await.unwrap();
    let elsewhere = view.digest(BETA).await.unwrap();
    drop(view);

    set_option(&fixture, ALPHA, DhcpOptionCode::DomainSearch, SEARCH_LIST).await;

    let view = fixture.store.read().await.unwrap();

    // The digest covers what an operator configured, and an option
    // value is that: a mirror that had missed the resolver a network
    // advertises and was told its copy was still correct would be
    // worse off than one with no digest at all.
    assert_ne!(view.digest(ALPHA).await.unwrap(), before);
    assert_eq!(
        view.digest(BETA).await.unwrap(),
        elsewhere,
        "a change in one network does not move another's digest"
    );

    // And the value is in the snapshot and in the history, under the
    // identity its kind renders -- the code's number, which is what an
    // operator writes.
    let snapshot = view.snapshot(ALPHA).await.unwrap();
    let (events, _) = resumed(view.history(ALPHA, &start(&fixture)).await.unwrap());
    for found in [&snapshot.events, &events] {
        assert_eq!(occurrences(found, ALPHA, "119"), 1);
        assert!(
            found.iter().any(|event| event.kind == EventKind::DhcpOption
                && event.resource_id == "119"
                && event
                    .state
                    .as_deref()
                    .is_some_and(|state| state.contains(SEARCH_LIST))),
            "no configured value in {found:?}"
        );
    }

    // And the other network has none, although the code is the same
    // code and so the same identity inside its own network.
    assert_eq!(occurrences(&snapshot.events, BETA, "119"), 0);
}

#[tokio::test]
async fn a_network_that_answers_a_configured_option_refuses_to_be_deleted() {
    let fixture = TwoNetworks::new("options-restrict").await;

    for network in [ALPHA, BETA] {
        set_option(&fixture, network, DhcpOptionCode::Router, "192.168.1.3").await;
    }

    // Every child table in this schema refuses the delete rather than
    // being quietly discarded with its parent, and this one is no
    // exception: an option value dropped with its network would be a
    // client answered with a derived router where an operator had
    // configured a different one, and the symptom would be a host that
    // cannot reach its own gateway.
    let view = fixture.store.read().await.unwrap();
    let mut networks = Vec::new();
    for network in [ALPHA, BETA] {
        networks.push(view.network(network).await.unwrap().unwrap());
    }
    drop(view);

    for network in &networks {
        let refusal = fixture
            .store
            .delete_network(&OPERATOR, &network.name, &network.cursor)
            .await
            .unwrap_err();

        assert!(
            matches!(&refusal, Error::Conflict { kind, .. } if *kind == "network"),
            "{refusal:?}"
        );
    }

    let view = fixture.store.read().await.unwrap();
    for network in [ALPHA, BETA] {
        assert_eq!(view.dhcp_options(network).await.unwrap().len(), 1);
    }
}
