//! What this front-end answers, asserted against the bytes.
//!
//! Every test here serves *two* networks at once, each publishing the
//! zone `lan` and each holding the name `printer.lan` at a different
//! address, and asserts what both of them said. A test that queried
//! one network would pass against a front-end that answered from
//! whichever row it reached first, which is the failure this phase
//! exists to prevent: a name that resolves to somebody else's host is
//! a working connection to the wrong machine.
//!
//! The header of every reply is read out of the datagram by hand --
//! the flags word whole, and the four counts -- so that an expectation
//! about the `aa` bit or about an empty answer section with one
//! authority record is an expectation about the wire and not about
//! what the server's own builder was asked for.

use std::net::Ipv4Addr;
use std::sync::Arc;

use hickory_server::proto::op::ResponseCode;
use hickory_server::proto::rr::rdata::A;
use hickory_server::proto::rr::{LowerName, Name, RData, Record, RecordType, TSigResponseContext};
use hickory_server::server::{Request, RequestInfo};
use hickory_server::zone_handler::{
    AuthLookup, AxfrPolicy, Catalog, LookupControlFlow, LookupError, LookupOptions, LookupRecords,
    ZoneHandler, ZoneType,
};
use teneral_store::BindingStore;

use crate::test_support::{
    AA, ALPHA, ALPHA_ADDRESS, ALPHA_UPSTREAM_ANSWER, BETA, BETA_ADDRESS, BETA_UPSTREAM_ANSWER,
    LABEL, LEASE_SECONDS, Lab, NAME, NOERROR, NXDOMAIN, OUTSIDE, QR, RA, RD, REFUSED, Reply,
    SUFFIX, StubUpstream, UPSTREAM_TTL, ZONE_TTL, bind_serving, operator, reply_from,
};

/// The hardware address a test's client presents in alpha.
const ALPHA_MAC: &str = "02:00:00:00:00:0b";
/// And in beta. Deliberately the same shape and a different value: the
/// same hardware address in two networks is two unrelated clients, and
/// nothing here should depend on them differing.
const BETA_MAC: &str = "02:00:00:00:00:0c";

// ---------------------------------------------------------------------
// The question the crate rests on: can a handler of our own be
// satisfied at all?
// ---------------------------------------------------------------------

/// A zone handler of this crate's own, answering one hard-coded name
/// after awaiting the store.
///
/// This exists to answer one question and keep it answered: hickory's
/// `ZoneHandler` is a third-party trait, and nothing before this crate
/// had established that an implementation of it could be written
/// against an *asynchronous* data source. Its lifetimes, its
/// `Send + Sync` bound and its return type all have to take one. The
/// handler below is the minimum that proves they do -- it awaits a
/// real view of the store before answering, so a trait that could only
/// take a synchronous lookup would not compile here, and then answers
/// a constant so that the test's verdict is about the trait rather than
/// about any of this crate's own logic.
struct ConstantZoneHandler {
    /// Awaited before answering, which is the whole point.
    store: Arc<dyn BindingStore>,
    /// The zone this handler claims.
    origin: LowerName,
    /// The name it answers, as a wire name.
    name: Name,
    /// What it answers with.
    address: Ipv4Addr,
}

#[async_trait::async_trait]
impl ZoneHandler for ConstantZoneHandler {
    fn zone_type(&self) -> ZoneType {
        ZoneType::Primary
    }

    fn axfr_policy(&self) -> AxfrPolicy {
        AxfrPolicy::Deny
    }

    fn origin(&self) -> &LowerName {
        &self.origin
    }

    async fn lookup(
        &self,
        name: &LowerName,
        rtype: RecordType,
        _request_info: Option<&RequestInfo<'_>>,
        _lookup_options: LookupOptions,
    ) -> LookupControlFlow<AuthLookup> {
        // The await that makes this a proof rather than a formality.
        let view = match self.store.read().await {
            Ok(view) => view,
            Err(_) => {
                return LookupControlFlow::Continue(Err(LookupError::from(ResponseCode::ServFail)));
            }
        };
        assert!(
            view.cursor().sequence() > 0,
            "the view was really opened before the answer was built"
        );

        if name == &LowerName::new(&self.name) && rtype == RecordType::A {
            LookupControlFlow::Continue(Ok(AuthLookup::answers(
                LookupRecords::Section(vec![Record::from_rdata(
                    self.name.clone(),
                    ZONE_TTL,
                    RData::A(A::from(self.address)),
                )]),
                None,
            )))
        } else {
            LookupControlFlow::Continue(Err(LookupError::from(ResponseCode::NXDomain)))
        }
    }

    async fn search(
        &self,
        request: &Request,
        lookup_options: LookupOptions,
    ) -> (LookupControlFlow<AuthLookup>, Option<TSigResponseContext>) {
        let info = match request.request_info() {
            Ok(info) => info,
            Err(error) => return (LookupControlFlow::Break(Err(error)), None),
        };
        let name = info.query.name();
        let rtype = info.query.query_type();

        (
            self.lookup(name, rtype, Some(&info), lookup_options).await,
            None,
        )
    }

    async fn nsec_records(
        &self,
        _name: &LowerName,
        _lookup_options: LookupOptions,
    ) -> LookupControlFlow<AuthLookup> {
        LookupControlFlow::Continue(Ok(AuthLookup::Empty))
    }

    fn metrics_label(&self) -> &'static str {
        "constant"
    }
}

#[tokio::test]
async fn a_handler_of_this_crates_own_answers_over_an_async_store_on_loopback() {
    let lab = Lab::new("constant-handler").await;

    // The same name in two catalogs, answering differently, which is
    // the arrangement every test below uses with the real handler.
    let mut catalogs = Vec::new();
    for address in [ALPHA_ADDRESS, BETA_ADDRESS] {
        let origin: Name = format!("{SUFFIX}.").parse().expect("a zone apex");
        let handler = ConstantZoneHandler {
            store: lab.store(),
            origin: LowerName::new(&origin),
            name: format!("{NAME}.").parse().expect("a name inside it"),
            address,
        };

        let mut catalog = Catalog::new();
        catalog.upsert(
            LowerName::new(&origin),
            vec![Arc::new(handler) as Arc<dyn ZoneHandler>],
        );
        catalogs.push(catalog);
    }

    let mut served = Vec::new();
    for catalog in catalogs {
        served.push(bind_serving(catalog).await);
    }

    for (expected, (_server, address)) in [ALPHA_ADDRESS, BETA_ADDRESS].into_iter().zip(&served) {
        let reply = reply_from(*address, NAME, RecordType::A).await;

        assert_eq!(reply.header.rcode(), NOERROR);
        assert!(
            reply.header.authoritative(),
            "a handler declaring itself primary answers with the aa bit set"
        );
        assert_eq!(reply.addresses(), vec![expected]);
    }
}

// ---------------------------------------------------------------------
// The real handler, over the store.
// ---------------------------------------------------------------------

#[tokio::test]
async fn an_operators_record_is_answered_from_the_network_that_holds_it() {
    let lab = Lab::new("static-record").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;

    let alpha = served.alpha.reply(NAME, RecordType::A).await;
    let beta = served.beta.reply(NAME, RecordType::A).await;

    assert_eq!(alpha.addresses(), vec![ALPHA_ADDRESS]);
    assert_eq!(beta.addresses(), vec![BETA_ADDRESS]);

    // The flags word whole, read out of the datagram: a response, with
    // the aa bit set, echoing the query's rd, and offering no recursion
    // of its own.
    assert_eq!(
        alpha.header.flags,
        QR | AA | RD,
        "{:#06x}",
        alpha.header.flags
    );
    assert_eq!(beta.header.flags, QR | AA | RD);
    assert_eq!(alpha.header.counts(), (1, 1, 0, 0));
    assert_eq!(beta.header.counts(), (1, 1, 0, 0));

    // Spelled out separately because it is the one flag somebody might
    // reasonably expect to be set and which must not be: this daemon
    // is an authority for its own zones and offers recursion to
    // nobody, so a client that wants a name outside them has to be
    // told, not silently served.
    assert_eq!(alpha.header.flags & RA, 0);
    assert_eq!(beta.header.flags & RA, 0);

    // And the lifetime an operator configured, in both.
    assert_eq!(alpha.answer_ttls(), vec![ZONE_TTL]);
    assert_eq!(beta.answer_ttls(), vec![ZONE_TTL]);

    // The whole datagram, which pins the encoding rather than the
    // record: a twelve octet header, the question restated as thirteen
    // octets of name and four of type and class, and an answer of the
    // same thirteen octet name, four of type and class, four of TTL,
    // two of record length and four of address.
    //
    // Worth noticing what that arithmetic says: the answer's owner name
    // is written out in full rather than as a two octet pointer back at
    // the question, so this reply is eleven octets longer than a
    // compressing server's would be. That is the library's encoder
    // rather than a choice of this project's, compression being
    // optional, and it is recorded here so that a byte-for-byte
    // comparison against another implementation is not surprised by it.
    assert_eq!(alpha.bytes.len(), 12 + 13 + 4 + 13 + 4 + 4 + 2 + 4);
    assert_eq!(beta.bytes.len(), alpha.bytes.len());
}

#[tokio::test]
async fn a_bindings_host_name_is_answered_with_the_zones_ttl() {
    let lab = Lab::new("binding-name").await;
    lab.binding(ALPHA, ALPHA_MAC, ALPHA_ADDRESS, LABEL).await;
    lab.binding(BETA, BETA_MAC, BETA_ADDRESS, LABEL).await;

    let served = lab.serve().await;

    let alpha = served.alpha.reply(NAME, RecordType::A).await;
    let beta = served.beta.reply(NAME, RecordType::A).await;

    assert_eq!(alpha.addresses(), vec![ALPHA_ADDRESS]);
    assert_eq!(beta.addresses(), vec![BETA_ADDRESS]);

    // An operator wrote the binding, so the name changes only when
    // that operator changes it and the zone's own lifetime is honest.
    assert_eq!(alpha.answer_ttls(), vec![ZONE_TTL]);
    assert_eq!(beta.answer_ttls(), vec![ZONE_TTL]);
}

#[tokio::test]
async fn a_clients_own_name_is_answered_with_no_cacheable_lifetime() {
    let lab = Lab::new("lease-name").await;
    for network in [ALPHA, BETA] {
        lab.accept_client_names(network).await;
    }
    lab.lease(ALPHA, ALPHA_MAC, ALPHA_ADDRESS, LABEL).await;
    lab.lease(BETA, BETA_MAC, BETA_ADDRESS, LABEL).await;

    let served = lab.serve().await;

    let alpha = served.alpha.reply(NAME, RecordType::A).await;
    let beta = served.beta.reply(NAME, RecordType::A).await;

    assert_eq!(alpha.addresses(), vec![ALPHA_ADDRESS]);
    assert_eq!(beta.addresses(), vec![BETA_ADDRESS]);

    // Zero, in both. A lease can be revoked by one control-API call,
    // and a resolver that had cached this for the zone's ten minutes
    // would answer with it after the address belonged to nobody.
    assert_eq!(alpha.answer_ttls(), vec![0]);
    assert_eq!(beta.answer_ttls(), vec![0]);
}

#[tokio::test]
async fn a_name_from_a_lapsed_lease_stops_being_answered_with_nothing_swept() {
    // The clearest demonstration of what reading per query buys. Only
    // a live lease holds a name, so the name stops being answered the
    // moment the lease does -- with nothing sweeping the row, nothing
    // invalidating a cache and the same catalog still serving.
    let lab = Lab::new("lapsed-lease").await;
    for network in [ALPHA, BETA] {
        lab.accept_client_names(network).await;
    }
    lab.lease(ALPHA, ALPHA_MAC, ALPHA_ADDRESS, LABEL).await;
    lab.lease(BETA, BETA_MAC, BETA_ADDRESS, LABEL).await;

    let served = lab.serve().await;
    assert_eq!(
        served.alpha.reply(NAME, RecordType::A).await.addresses(),
        vec![ALPHA_ADDRESS]
    );
    assert_eq!(
        served.beta.reply(NAME, RecordType::A).await.addresses(),
        vec![BETA_ADDRESS]
    );

    lab.clock.advance(LEASE_SECONDS + 1);

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply(NAME, RecordType::A).await;

        assert_eq!(
            reply.header.rcode(),
            NXDOMAIN,
            "a lapsed lease holds no name, so the name no longer exists"
        );
        assert!(reply.header.authoritative());
        assert_eq!(reply.header.counts(), (1, 0, 1, 0));
    }
}

#[tokio::test]
async fn one_networks_lease_and_the_others_binding_carry_different_lifetimes() {
    // The two halves of the lifetime split, in one process, for one
    // name. A front-end that had picked a lifetime per zone rather than
    // per origin would answer these two identically.
    let lab = Lab::new("ttl-split").await;
    lab.accept_client_names(ALPHA).await;
    lab.lease(ALPHA, ALPHA_MAC, ALPHA_ADDRESS, LABEL).await;
    lab.binding(BETA, BETA_MAC, BETA_ADDRESS, LABEL).await;

    let served = lab.serve().await;

    let alpha = served.alpha.reply(NAME, RecordType::A).await;
    let beta = served.beta.reply(NAME, RecordType::A).await;

    assert_eq!(alpha.addresses(), vec![ALPHA_ADDRESS]);
    assert_eq!(alpha.answer_ttls(), vec![0]);
    assert_eq!(beta.addresses(), vec![BETA_ADDRESS]);
    assert_eq!(beta.answer_ttls(), vec![ZONE_TTL]);
}

#[tokio::test]
async fn an_operators_record_beats_a_clients_own_name_in_both_networks() {
    // The precedence is the store's and is not restated by this crate.
    // What this asserts is that the front-end carries it to the wire,
    // including the lifetime that follows from it: the answer is the
    // operator's address at the zone's TTL and not the client's at
    // zero.
    let lab = Lab::new("precedence").await;
    for (network, address, mac) in [
        (ALPHA, ALPHA_ADDRESS, ALPHA_MAC),
        (BETA, BETA_ADDRESS, BETA_MAC),
    ] {
        lab.accept_client_names(network).await;
        lab.lease(network, mac, Ipv4Addr::new(10, 0, 0, 99), LABEL)
            .await;
        lab.record(network, NAME, address).await;
    }

    let served = lab.serve().await;

    let alpha = served.alpha.reply(NAME, RecordType::A).await;
    let beta = served.beta.reply(NAME, RecordType::A).await;

    assert_eq!(alpha.addresses(), vec![ALPHA_ADDRESS]);
    assert_eq!(alpha.answer_ttls(), vec![ZONE_TTL]);
    assert_eq!(beta.addresses(), vec![BETA_ADDRESS]);
    assert_eq!(beta.answer_ttls(), vec![ZONE_TTL]);
}

#[tokio::test]
async fn a_name_only_one_network_holds_is_an_nxdomain_in_the_other() {
    // The sharpest cross-network case. Both networks publish `lan`,
    // only alpha holds the name, and beta must deny it rather than
    // answer from the row it can see in the same database.
    let lab = Lab::new("one-sided").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;

    let served = lab.serve().await;

    let alpha = served.alpha.reply(NAME, RecordType::A).await;
    assert_eq!(alpha.addresses(), vec![ALPHA_ADDRESS]);

    let beta = served.beta.reply(NAME, RecordType::A).await;
    assert_eq!(beta.header.rcode(), NXDOMAIN);
    assert!(beta.addresses().is_empty());
}

#[tokio::test]
async fn a_name_inside_the_zone_that_nothing_holds_is_an_authoritative_nxdomain() {
    let lab = Lab::new("nxdomain").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply("nothing.lan", RecordType::A).await;

        assert_eq!(reply.header.rcode(), NXDOMAIN);
        assert!(
            reply.header.authoritative(),
            "the zone this daemon publishes is the authority that denies the name"
        );
        // One question, no answer, the SOA, nothing additional. Read
        // out of the datagram.
        assert_eq!(reply.header.counts(), (1, 0, 1, 0));
        // The whole flags word, rcode included: a response, declaring
        // itself authoritative, echoing the query's rd, offering no
        // recursion of its own, and saying the name does not exist.
        assert_eq!(
            reply.header.flags,
            QR | AA | RD | NXDOMAIN,
            "{:#06x}",
            reply.header.flags
        );

        let soa = reply.authority_soa();
        assert_eq!(soa.mname.to_ascii(), "lan.");
        assert_eq!(soa.rname.to_ascii(), "hostmaster.lan.");
    }
}

#[tokio::test]
async fn an_aaaa_query_for_a_name_with_only_an_a_is_nodata_and_not_nxdomain() {
    // The distinction that breaks clients when it is wrong. NXDOMAIN
    // here would make a client give up on every type at once, and with
    // no AAAA anywhere in this tree an AAAA query for a local name is
    // the ordinary case rather than an edge one.
    let lab = Lab::new("nodata").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply(NAME, RecordType::AAAA).await;

        assert_eq!(
            reply.header.rcode(),
            NOERROR,
            "the name exists, so the status is NOERROR and the answer section is empty"
        );
        assert_eq!(reply.header.counts(), (1, 0, 1, 0));
        assert!(reply.header.authoritative());

        // And the SOA, which is what tells a resolver how long the
        // absence of this type is good for.
        let soa = reply.authority_soa();
        assert_eq!(soa.mname.to_ascii(), "lan.");
        assert_eq!(reply.authority_ttl(), ZONE_TTL);
    }

    // The A still answers, in each network's own right, which is what
    // makes the reply above an absence of a type and not of a name.
    assert_eq!(
        served.alpha.reply(NAME, RecordType::A).await.addresses(),
        vec![ALPHA_ADDRESS]
    );
    assert_eq!(
        served.beta.reply(NAME, RecordType::A).await.addresses(),
        vec![BETA_ADDRESS]
    );
}

#[tokio::test]
async fn the_apex_answers_an_soa_derived_from_its_own_suffix() {
    let lab = Lab::new("soa").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply(SUFFIX, RecordType::SOA).await;

        assert_eq!(reply.header.rcode(), NOERROR);
        assert!(reply.header.authoritative());
        assert_eq!(reply.header.counts(), (1, 1, 0, 0));

        let soa = match &reply.message.answers[0].data {
            RData::SOA(soa) => soa,
            other => panic!("the apex answered {other:?} rather than an SOA"),
        };

        // Derived, not configured: the apex itself as the primary name
        // server rather than a host inside the zone, and `hostmaster.`
        // in front of the apex as the mail box.
        assert_eq!(soa.mname.to_ascii(), "lan.");
        assert_eq!(soa.rname.to_ascii(), "hostmaster.lan.");
        assert_eq!(soa.refresh, 1200);
        assert_eq!(soa.retry, 180);
        assert_eq!(soa.expire, 1_209_600);
        assert_eq!(soa.minimum, 600);
        assert_eq!(reply.message.answers[0].ttl, ZONE_TTL);
    }
}

#[tokio::test]
async fn the_apex_answers_a_type_it_does_not_hold_as_nodata() {
    // The apex exists whatever else the zone holds, because it holds
    // the SOA, so a type it does not carry is an absence of a type and
    // not a denial of the zone's own name.
    let lab = Lab::new("apex-nodata").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply(SUFFIX, RecordType::A).await;

        assert_eq!(reply.header.rcode(), NOERROR);
        assert_eq!(reply.header.counts(), (1, 0, 1, 0));
        assert_eq!(reply.authority_soa().mname.to_ascii(), "lan.");
    }
}

#[tokio::test]
async fn the_serial_is_a_position_in_the_stores_order_and_moves_with_a_record() {
    let lab = Lab::new("serial").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let before = {
        let served = lab.serve().await;
        let alpha = served.alpha.reply(SUFFIX, RecordType::SOA).await;
        let beta = served.beta.reply(SUFFIX, RecordType::SOA).await;

        // Each network's serial is its own: beta's zone and records
        // were written after alpha's, so beta is further along the one
        // order the store keeps.
        assert!(
            serial(&beta) > serial(&alpha),
            "beta {} should be past alpha {}",
            serial(&beta),
            serial(&alpha)
        );

        (serial(&alpha), serial(&beta))
    };

    // A record written into alpha's zone, and nothing in beta's.
    lab.record(ALPHA, "scanner.lan", Ipv4Addr::new(10, 0, 0, 21))
        .await;

    let served = lab.serve().await;
    let after = (
        serial(&served.alpha.reply(SUFFIX, RecordType::SOA).await),
        serial(&served.beta.reply(SUFFIX, RecordType::SOA).await),
    );

    assert!(
        after.0 > before.0,
        "a record written into the zone moves its serial: {} then {}",
        before.0,
        after.0
    );
    assert_eq!(
        after.1, before.1,
        "and a write in another network's zone does not move this one's"
    );
}

#[tokio::test]
async fn a_name_outside_every_zone_the_network_publishes_is_refused() {
    // Nothing forwards in this crate, so a name no zone covers reaches
    // no handler at all and the catalog refuses it. REFUSED rather than
    // SERVFAIL is the honest answer: there is a policy here and not a
    // failure, and a client retrying a SERVFAIL retries forever.
    let lab = Lab::new("outside").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply("www.debian.org", RecordType::A).await;

        assert_eq!(reply.header.rcode(), REFUSED);
        assert_eq!(reply.header.counts(), (1, 0, 0, 0));
    }
}

#[tokio::test]
async fn a_query_name_no_zone_could_hold_is_denied_rather_than_erroring() {
    // Everything derived from a query is attacker-controlled. The store
    // answers a name that is not a name with nothing held rather than
    // with an error, deliberately, so that an unauthenticated byte on
    // the wire cannot reach an error path -- and this is that asymmetry
    // arriving on the wire as an ordinary denial.
    let lab = Lab::new("hostile-name").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;

    for name in ["under_score.lan", "-leading.lan", "trailing-.lan"] {
        for listener in [&served.alpha, &served.beta] {
            let reply = listener.reply(name, RecordType::A).await;

            assert_eq!(
                reply.header.rcode(),
                NXDOMAIN,
                "{name} should be denied and not fail"
            );
            assert!(reply.header.authoritative());
            assert_eq!(reply.header.counts(), (1, 0, 1, 0));
        }
    }

    // And the name the zone does hold is still answered afterwards, in
    // each network's own right, so the denials above are not a server
    // that stopped working.
    assert_eq!(
        served.alpha.reply(NAME, RecordType::A).await.addresses(),
        vec![ALPHA_ADDRESS]
    );
    assert_eq!(
        served.beta.reply(NAME, RecordType::A).await.addresses(),
        vec![BETA_ADDRESS]
    );
}

#[tokio::test]
async fn a_zone_removed_through_the_api_stops_being_answered_for_at_once() {
    // The property a cache would not have. The catalog was built when
    // both networks published `lan`; alpha's zone is then removed, and
    // alpha stops being authoritative on the very next query with
    // nothing rebuilt and nothing invalidated.
    let lab = Lab::new("zone-removed").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;
    assert_eq!(
        served.alpha.reply(NAME, RecordType::A).await.addresses(),
        vec![ALPHA_ADDRESS]
    );

    let view = lab.store.read().await.expect("a view");
    let zone = view
        .zone(ALPHA, SUFFIX)
        .await
        .expect("the zone")
        .expect("a zone the fixture created");
    let record = view
        .static_records_named(ALPHA, NAME)
        .await
        .expect("the record")
        .pop()
        .expect("a record the fixture created");
    drop(view);

    // A zone with records still inside it refuses to be removed, so
    // the record goes first.
    lab.store
        .delete_static_record(&operator(), ALPHA, NAME, &record.data, &record.cursor)
        .await
        .expect("the record removed");
    lab.store
        .delete_zone(&operator(), ALPHA, SUFFIX, &zone.cursor)
        .await
        .expect("the zone removed");

    let alpha = served.alpha.reply(NAME, RecordType::A).await;
    assert_eq!(
        alpha.header.rcode(),
        REFUSED,
        "a handler whose zone the store no longer holds is not an authority for it"
    );

    // Beta is untouched, which is the other half of the property: one
    // network's configuration change does not reach the other's
    // answers.
    assert_eq!(
        served.beta.reply(NAME, RecordType::A).await.addresses(),
        vec![BETA_ADDRESS]
    );
}

#[tokio::test]
async fn a_name_an_operator_published_twice_answers_with_both_addresses() {
    // One name on two hosts is how a service is published, so a second
    // record for a name is a write rather than a conflict and the store
    // refuses to choose between two things somebody wrote on purpose.
    let lab = Lab::new("two-addresses").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(ALPHA, NAME, Ipv4Addr::new(10, 0, 0, 31)).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;

    let alpha = served.alpha.reply(NAME, RecordType::A).await;
    assert_eq!(
        alpha.addresses(),
        vec![ALPHA_ADDRESS, Ipv4Addr::new(10, 0, 0, 31)]
    );
    assert_eq!(alpha.header.counts(), (1, 2, 0, 0));

    // And beta still answers with its own one address, so the pair
    // above did not leak across.
    assert_eq!(
        served.beta.reply(NAME, RecordType::A).await.addresses(),
        vec![BETA_ADDRESS]
    );
}

#[tokio::test]
async fn a_zone_with_the_ttl_an_operator_chose_publishes_that_lifetime() {
    // The TTL is read per query rather than captured when the catalog
    // was built, so an operator's change takes effect without a
    // restart. Each network's own value, and they differ.
    let lab = Lab::new("ttl-change").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;
    assert_eq!(
        served.alpha.reply(NAME, RecordType::A).await.answer_ttls(),
        vec![ZONE_TTL]
    );

    let view = lab.store.read().await.expect("a view");
    let zone = view
        .zone(ALPHA, SUFFIX)
        .await
        .expect("the zone")
        .expect("a zone the fixture created");
    drop(view);

    lab.store
        .update_zone(&operator(), ALPHA, SUFFIX, &zone.cursor, 30)
        .await
        .expect("a new lifetime");

    assert_eq!(
        served.alpha.reply(NAME, RecordType::A).await.answer_ttls(),
        vec![30],
        "the answer carries the lifetime the store holds now"
    );
    assert_eq!(
        served.beta.reply(NAME, RecordType::A).await.answer_ttls(),
        vec![ZONE_TTL],
        "and the other network's zone is unchanged"
    );
}

/// The serial out of a reply whose answer section is an SOA.
fn serial(reply: &Reply) -> u32 {
    match &reply.message.answers[0].data {
        RData::SOA(soa) => soa.serial,
        other => panic!("expected an SOA, got {other:?}"),
    }
}

#[tokio::test]
async fn a_zone_inside_another_answers_for_the_names_below_it() {
    // The mechanism one catalog per network rests on: routing is
    // positional, a query name's labels being walked off until an entry
    // is found, so the deeper of two zones answers for the names below
    // it without the two ever being compared. Both networks publish
    // both zones and hold the same name in the deeper one, at different
    // addresses.
    let lab = Lab::new("nested-zones").await;
    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        lab.zone(network, "guest.lan").await;
        lab.record(network, "host.guest.lan", address).await;
    }

    let served = lab.serve().await;

    assert_eq!(
        served
            .alpha
            .reply("host.guest.lan", RecordType::A)
            .await
            .addresses(),
        vec![ALPHA_ADDRESS]
    );
    assert_eq!(
        served
            .beta
            .reply("host.guest.lan", RecordType::A)
            .await
            .addresses(),
        vec![BETA_ADDRESS]
    );

    // And which zone denied a name says which handler the query
    // reached, because the SOA names its own apex. A miss below
    // `guest.lan` is denied by `guest.lan`, and a miss directly below
    // `lan` by `lan`.
    for listener in [&served.alpha, &served.beta] {
        let deep = listener.reply("absent.guest.lan", RecordType::A).await;
        assert_eq!(deep.header.rcode(), NXDOMAIN);
        assert_eq!(deep.authority_soa().mname.to_ascii(), "guest.lan.");

        let shallow = listener.reply("absent.lan", RecordType::A).await;
        assert_eq!(shallow.header.rcode(), NXDOMAIN);
        assert_eq!(shallow.authority_soa().mname.to_ascii(), "lan.");
    }
}

#[tokio::test]
async fn a_record_in_the_deeper_zone_does_not_move_the_shallower_ones_serial() {
    // The other half of what a zone inside another means: a record
    // belongs to the most specific zone its name falls inside, so a
    // write into `guest.lan` is not a change to `lan`. Without the
    // label-boundary test that decides this, every write anywhere below
    // `lan` would move `lan`'s serial too.
    let lab = Lab::new("nested-serial").await;
    for network in [ALPHA, BETA] {
        lab.zone(network, "guest.lan").await;
    }

    let before = {
        let served = lab.serve().await;
        (
            serial(&served.alpha.reply(SUFFIX, RecordType::SOA).await),
            serial(&served.alpha.reply("guest.lan", RecordType::SOA).await),
        )
    };

    lab.record(ALPHA, "host.guest.lan", ALPHA_ADDRESS).await;
    lab.record(BETA, "host.guest.lan", BETA_ADDRESS).await;

    let served = lab.serve().await;
    let after = (
        serial(&served.alpha.reply(SUFFIX, RecordType::SOA).await),
        serial(&served.alpha.reply("guest.lan", RecordType::SOA).await),
    );

    assert_eq!(
        after.0, before.0,
        "the shallower zone did not change: {} then {}",
        before.0, after.0
    );
    assert!(
        after.1 > before.1,
        "the deeper zone did: {} then {}",
        before.1,
        after.1
    );

    // And beta, whose own `guest.lan` moved, is a separate zone with a
    // separate serial.
    assert!(
        serial(&served.beta.reply("guest.lan", RecordType::SOA).await) > after.1,
        "beta's write came after alpha's"
    );
}

#[tokio::test]
async fn a_zone_transfer_is_refused_in_both_networks() {
    // There is no secondary, no notify and no consumer for a transfer,
    // and a zone that could be transferred would hand one network's
    // whole name space to whoever asked. REFUSED rather than NOTIMP,
    // because the server does implement the question and has been
    // configured not to answer it.
    let lab = Lab::new("axfr").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply(SUFFIX, RecordType::AXFR).await;

        assert_eq!(reply.header.rcode(), REFUSED);
        assert_eq!(reply.header.counts(), (1, 0, 0, 0));
    }
}

// ---------------------------------------------------------------------
// What an address is called.
// ---------------------------------------------------------------------

/// The reverse name of an address, as a client asks it.
fn reverse(address: Ipv4Addr) -> String {
    let [a, b, c, d] = address.octets();

    format!("{d}.{c}.{b}.{a}.in-addr.arpa")
}

#[tokio::test]
async fn one_address_reverses_to_each_networks_own_name() {
    // The reverse of the forward case this crate exists for: one
    // address, held in both networks, under two different names. An
    // index on a record's data alone, or a handler that did not carry
    // its network, would answer both with whichever row it reached
    // first -- and a PTR is the answer people put into access-control
    // lists.
    let lab = Lab::new("reverse-two-networks").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, "kettle.lan", ALPHA_ADDRESS).await;

    let served = lab.serve().await;
    let asked = reverse(ALPHA_ADDRESS);

    for (listener, expected) in [
        (&served.alpha, "printer.lan."),
        (&served.beta, "kettle.lan."),
    ] {
        let reply = listener.reply(&asked, RecordType::PTR).await;

        assert_eq!(reply.header.rcode(), NOERROR);
        assert!(
            reply.header.authoritative(),
            "the prefix is this interface's, so this daemon is the authority for its names"
        );
        assert_eq!(reply.header.counts(), (1, 1, 0, 0));
        assert_eq!(reply.ptr_names(), vec![expected.to_owned()]);
    }
}

#[tokio::test]
async fn a_reservation_and_a_lease_reverse_with_the_lifetimes_their_origins_imply() {
    // The TTL split, in the reverse direction, in one process on one
    // address. The probe hands back the forward answer, so the two
    // directions cannot disagree about how long a name may be cached --
    // which is the reason the reverse record is derived from that
    // answer rather than from a reverse rule of its own.
    let lab = Lab::new("reverse-ttl-split").await;
    lab.accept_client_names(ALPHA).await;
    lab.lease(ALPHA, ALPHA_MAC, ALPHA_ADDRESS, LABEL).await;
    lab.binding(BETA, BETA_MAC, ALPHA_ADDRESS, LABEL).await;

    let served = lab.serve().await;
    let asked = reverse(ALPHA_ADDRESS);

    let alpha = served.alpha.reply(&asked, RecordType::PTR).await;
    assert_eq!(alpha.ptr_names(), vec![format!("{NAME}.")]);
    assert_eq!(
        alpha.answer_ttls(),
        vec![0],
        "a lease can be revoked by one API call, so nothing may cache its name"
    );

    let beta = served.beta.reply(&asked, RecordType::PTR).await;
    assert_eq!(beta.ptr_names(), vec![format!("{NAME}.")]);
    assert_eq!(
        beta.answer_ttls(),
        vec![ZONE_TTL],
        "an operator wrote the reservation, so the zone's lifetime is honest"
    );
}

#[tokio::test]
async fn a_type_a_reverse_name_does_not_hold_is_nodata_and_the_name_still_reverses() {
    let lab = Lab::new("reverse-nodata").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, "kettle.lan", ALPHA_ADDRESS).await;

    let served = lab.serve().await;
    let asked = reverse(ALPHA_ADDRESS);

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply(&asked, RecordType::A).await;

        assert_eq!(
            reply.header.rcode(),
            NOERROR,
            "the name exists and holds no address record"
        );
        assert_eq!(reply.header.counts(), (1, 0, 0, 0));

        // And the PTR is still there, which is what makes the reply
        // above an absence of a type rather than of a name.
        assert_eq!(
            listener
                .reply(&asked, RecordType::PTR)
                .await
                .header
                .counts(),
            (1, 1, 0, 0)
        );
    }
}

// ---------------------------------------------------------------------
// What leaves the box, and what does not.
//
// Every test below binds its own stub upstream on a loopback address of
// its own, because `make test` has no network. Each asserts the answer
// *and* what the stub was asked, because a front-end that forwarded a
// query and then denied the name anyway would satisfy the first
// assertion and fail the rule.
// ---------------------------------------------------------------------

/// Two stubs, one per network, answering the same name differently, and
/// both networks configured to forward to their own.
///
/// Returned rather than held in the fixture because the stubs have to
/// exist before the catalogs are built: the resolvers are read when the
/// catalog is, which is the same bound the zone list has.
async fn two_upstreams(lab: &Lab) -> (StubUpstream, StubUpstream) {
    let alpha = StubUpstream::answering(OUTSIDE, ALPHA_UPSTREAM_ANSWER).await;
    let beta = StubUpstream::answering(OUTSIDE, BETA_UPSTREAM_ANSWER).await;

    lab.resolver(ALPHA, alpha.address()).await;
    lab.resolver(BETA, beta.address()).await;

    (alpha, beta)
}

#[tokio::test]
async fn two_networks_forwarding_one_name_each_get_their_own_upstreams_answer() {
    // The test that a resolver cache is not shared, which is this
    // front-end's one piece of state that would leak between networks
    // without anybody writing a line of code to make it. The two
    // upstreams answer *one name* with two different addresses, which is
    // the ordinary split-horizon case, and a cache keyed by name behind
    // both catalogs would answer the second network with the first
    // one's value.
    let lab = Lab::new("forward-cache").await;
    let (alpha_upstream, beta_upstream) = two_upstreams(&lab).await;

    let served = lab.serve().await;

    // Both orders, twice each: the first round fills whatever caches
    // exist and the second is the one that would come out of them.
    for round in 0..2 {
        for (listener, expected) in [
            (&served.alpha, ALPHA_UPSTREAM_ANSWER),
            (&served.beta, BETA_UPSTREAM_ANSWER),
        ] {
            let reply = listener.reply(OUTSIDE, RecordType::A).await;
            assert_eq!(reply.addresses(), vec![expected], "round {round}");
        }

        for (listener, expected) in [
            (&served.beta, BETA_UPSTREAM_ANSWER),
            (&served.alpha, ALPHA_UPSTREAM_ANSWER),
        ] {
            let reply = listener.reply(OUTSIDE, RecordType::A).await;
            assert_eq!(reply.addresses(), vec![expected], "round {round}, reversed");
        }
    }

    // And each stub was asked by its own network only, which is the
    // same property read from the other end: a shared cache would show
    // up here as one stub asked and the other never.
    for upstream in [&alpha_upstream, &beta_upstream] {
        assert!(
            upstream.asked().iter().all(|name| name == OUTSIDE),
            "{:?}",
            upstream.asked()
        );
        assert!(!upstream.asked().is_empty());
    }
}

#[tokio::test]
async fn a_forwarded_answer_carries_the_upstreams_lifetime_and_no_authority_of_ours() {
    let lab = Lab::new("forward-shape").await;
    let (_alpha_upstream, _beta_upstream) = two_upstreams(&lab).await;

    let served = lab.serve().await;

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply(OUTSIDE, RecordType::A).await;

        assert_eq!(reply.header.rcode(), NOERROR);
        assert!(
            !reply.header.authoritative(),
            "a forwarded answer is somebody else's, and saying otherwise would be a claim \
             this daemon cannot make"
        );
        assert_eq!(
            reply.header.flags & RA,
            RA,
            "a network that forwards does offer recursion"
        );
        assert_eq!(
            reply.answer_ttls(),
            vec![UPSTREAM_TTL],
            "the lifetime is the upstream's, not this zone's and not zero"
        );
    }
}

#[tokio::test]
async fn a_network_with_no_upstreams_refuses_what_the_other_forwards() {
    // Decided by configuration and nothing else: one network forwards
    // and the other does not, in one process, for one name. REFUSED is
    // the honest answer for the second -- there is a policy here and
    // not a failure, and a client retrying a SERVFAIL retries forever.
    let lab = Lab::new("no-upstream").await;
    let upstream = StubUpstream::answering(OUTSIDE, ALPHA_UPSTREAM_ANSWER).await;
    lab.resolver(ALPHA, upstream.address()).await;

    let served = lab.serve().await;

    let alpha = served.alpha.reply(OUTSIDE, RecordType::A).await;
    assert_eq!(alpha.addresses(), vec![ALPHA_UPSTREAM_ANSWER]);

    let beta = served.beta.reply(OUTSIDE, RecordType::A).await;
    assert_eq!(beta.header.rcode(), REFUSED);
    assert_eq!(beta.header.counts(), (1, 0, 0, 0));

    // And the network that forwards nowhere sent nothing to the other
    // network's resolver, which is what a configured upstream being
    // per-network means.
    assert!(
        upstream.asked().iter().all(|name| name == OUTSIDE),
        "{:?}",
        upstream.asked()
    );
}

#[tokio::test]
async fn a_single_label_query_is_denied_locally_while_a_dotted_one_is_forwarded() {
    // The reference implementation forwards a single-label name by
    // default and has a switch that stops it; the client is told
    // NXDOMAIN either way, so the difference is invisible to the client
    // and visible only on the wire going out. Here there is no switch,
    // and the stub is what sees the difference.
    let lab = Lab::new("single-label").await;
    let (alpha_upstream, beta_upstream) = two_upstreams(&lab).await;

    let served = lab.serve().await;

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply("single", RecordType::A).await;

        assert_eq!(reply.header.rcode(), NXDOMAIN);
        assert!(
            !reply.header.authoritative(),
            "this daemon is not the authority for the root, and says so"
        );
        assert_eq!(reply.header.counts(), (1, 0, 0, 0));
    }

    for upstream in [&alpha_upstream, &beta_upstream] {
        upstream.asked_nothing();
    }

    // The dotted name goes out, in both networks, which is what says
    // the denial above is a rule about one shape of name rather than a
    // forwarder that is not working.
    for listener in [&served.alpha, &served.beta] {
        assert_eq!(
            listener.reply(OUTSIDE, RecordType::A).await.header.rcode(),
            NOERROR
        );
    }
    for upstream in [&alpha_upstream, &beta_upstream] {
        assert!(upstream.asked().contains(&OUTSIDE.to_owned()));
    }
}

#[tokio::test]
async fn an_unheld_address_in_our_own_prefix_is_denied_locally_and_never_asked_about() {
    // The leak this handler closes. By default the reference
    // implementation forwards a reverse query for an address inside its
    // own served prefix that it holds no record for, which tells
    // whoever the upstream is which of one's own addresses are unused,
    // one query at a time.
    let lab = Lab::new("reverse-unheld").await;
    let (alpha_upstream, beta_upstream) = two_upstreams(&lab).await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;
    let unheld = reverse(Ipv4Addr::new(10, 0, 0, 77));

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply(&unheld, RecordType::PTR).await;

        assert_eq!(reply.header.rcode(), NXDOMAIN);
        assert!(
            reply.header.authoritative(),
            "nothing outside this daemon can say what an address on its own link is called"
        );
        assert_eq!(
            reply.header.counts(),
            (1, 0, 0, 0),
            "a reverse zone nobody configured has no SOA to deny with"
        );
    }

    for upstream in [&alpha_upstream, &beta_upstream] {
        upstream.asked_nothing();
    }

    // While the address each network *does* hold still reverses, so the
    // denials above are not a handler that answers nothing.
    assert_eq!(
        served
            .alpha
            .reply(&reverse(ALPHA_ADDRESS), RecordType::PTR)
            .await
            .ptr_names(),
        vec![format!("{NAME}.")]
    );
    assert_eq!(
        served
            .beta
            .reply(&reverse(BETA_ADDRESS), RecordType::PTR)
            .await
            .ptr_names(),
        vec![format!("{NAME}.")]
    );
}

#[tokio::test]
async fn a_reverse_query_for_private_space_that_is_not_ours_is_denied_locally() {
    // The other half of the reverse rule. These addresses are not on
    // this link, so only whoever runs the network they are on could say
    // what they are called -- and asking an upstream resolver tells it
    // about addressing it has no business knowing. Note the first case:
    // inside 10/8, which this interface's prefix is cut out of, and
    // outside the prefix itself.
    let lab = Lab::new("bogus-priv").await;
    let (alpha_upstream, beta_upstream) = two_upstreams(&lab).await;

    let served = lab.serve().await;

    for address in [
        Ipv4Addr::new(10, 1, 2, 3),
        Ipv4Addr::new(172, 16, 0, 1),
        Ipv4Addr::new(172, 31, 255, 254),
        Ipv4Addr::new(192, 168, 1, 1),
        Ipv4Addr::new(169, 254, 1, 1),
        Ipv4Addr::new(100, 64, 0, 1),
        Ipv4Addr::new(100, 127, 255, 254),
    ] {
        for listener in [&served.alpha, &served.beta] {
            let reply = listener.reply(&reverse(address), RecordType::PTR).await;

            assert_eq!(reply.header.rcode(), NXDOMAIN, "{address}");
            assert_eq!(reply.header.counts(), (1, 0, 0, 0), "{address}");
        }
    }

    for upstream in [&alpha_upstream, &beta_upstream] {
        upstream.asked_nothing();
    }
}

#[tokio::test]
async fn a_reverse_query_for_a_public_address_is_forwarded() {
    // The bound on the rule above, and the reason it is a list of
    // ranges rather than "no reverse query ever leaves": a reverse
    // query for a public address has an authority somewhere, and a
    // client on a network that forwards is entitled to the answer.
    let lab = Lab::new("reverse-public").await;
    let (alpha_upstream, beta_upstream) = two_upstreams(&lab).await;

    let served = lab.serve().await;
    let asked = reverse(Ipv4Addr::new(1, 1, 1, 1));

    for listener in [&served.alpha, &served.beta] {
        // The stub holds no PTR, so the answer itself is a denial. What
        // is asserted is the question having been asked.
        let reply = listener.reply(&asked, RecordType::PTR).await;
        assert_eq!(reply.header.rcode(), NXDOMAIN);
        assert!(!reply.header.authoritative());
    }

    for upstream in [&alpha_upstream, &beta_upstream] {
        assert!(
            upstream.asked().contains(&asked),
            "{:?} does not include {asked}",
            upstream.asked()
        );
    }
}

#[tokio::test]
async fn a_miss_inside_a_published_zone_is_not_forwarded_although_the_network_forwards() {
    // The rule that needed no code. "Serve this domain locally and
    // never ask anybody else about it" is what a per-network zone *is*
    // here: the zone handler answers a miss inside its own suffix
    // authoritatively, so there is nothing left for a second rule to
    // do. This is that claim asserted rather than asserted in prose --
    // both networks forward, and neither forwards this.
    let lab = Lab::new("local-zone").await;
    let (alpha_upstream, beta_upstream) = two_upstreams(&lab).await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply("nothing.lan", RecordType::A).await;

        assert_eq!(reply.header.rcode(), NXDOMAIN);
        assert!(reply.header.authoritative());
        // The zone's own SOA, which is what distinguishes this denial
        // from the reverse one above: a forward zone is a resource an
        // operator created and has a lifetime to deny for.
        assert_eq!(reply.header.counts(), (1, 0, 1, 0));
        assert_eq!(reply.authority_soa().mname.to_ascii(), "lan.");
    }

    for upstream in [&alpha_upstream, &beta_upstream] {
        upstream.asked_nothing();
    }
}
