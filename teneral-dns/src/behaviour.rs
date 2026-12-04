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

use crate::catalog_for;
use crate::test_support::{
    AA, ALPHA, ALPHA_ADDRESS, ALPHA_UPSTREAM_ANSWER, BETA, BETA_ADDRESS, BETA_UPSTREAM_ANSWER,
    LABEL, LEASE_SECONDS, Lab, NAME, NOERROR, NXDOMAIN, OUTSIDE, QR, RA, RD, REFUSED, Reply,
    SERVER_ADDRESS, SUFFIX, StubUpstream, UPSTREAM_TTL, ZONE_TTL, bind_serving, operator, prefix,
    reply_from,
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
        // One authority record, and it is the zone's own NS. The
        // library asks a successful SOA answer's handler for the NS at
        // its origin and puts what comes back in the authority
        // section, which is the shape the reference implementation was
        // measured emitting for the same question -- one SOA answered,
        // one NS beside it. Before the apex NS existed this count was
        // nought and every apex SOA query left a warning in the log.
        assert_eq!(reply.header.counts(), (1, 1, 1, 0));
        match &reply.message.authorities[0].data {
            RData::NS(ns) => assert_eq!(ns.to_ascii(), "ns.lan."),
            other => panic!("an SOA answer's authority section holds {other:?}"),
        }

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

    // A character outside either rule, a leading hyphen and a trailing
    // one: three names the grammar refuses whichever of its two
    // character rules is applied, so none of them depends on the split
    // between a record's name and a host's. An underscore is
    // deliberately *not* here any more -- it is a legal record name,
    // and what it gets is the ordinary denial of a name nothing holds,
    // asserted where the text record that uses one is.
    for name in ["pr!nter.lan", "-leading.lan", "trailing-.lan"] {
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

/// The alias every chase test asks about.
const ALIAS: &str = "www.lan";

/// A name inside the zone that no test configures, for the chase that
/// stops at a target the network does not hold.
const MISSING: &str = "nothing.lan";

#[tokio::test]
async fn an_alias_is_chased_within_the_networks_own_zones_and_both_records_come_back() {
    // What a chase is for, and the half the reference implementation
    // agrees with: the alias and the target's address in one
    // authoritative answer, so a resolver does not have to ask again
    // (`dns-cname-chased-within-held-names`).
    let lab = Lab::new("cname-chase").await;
    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        lab.record(network, NAME, address).await;
        lab.alias(network, ALIAS, NAME).await;
    }

    let served = lab.serve().await;

    for (listener, address) in [(&served.alpha, ALPHA_ADDRESS), (&served.beta, BETA_ADDRESS)] {
        let reply = listener.reply(ALIAS, RecordType::A).await;

        assert_eq!(reply.header.rcode(), NOERROR);
        assert!(
            reply.header.authoritative(),
            "a chase inside our own zones is still our own answer"
        );
        assert_eq!(reply.header.counts(), (1, 2, 0, 0));
        assert_eq!(reply.cname_targets(), vec!["printer.lan."]);
        assert_eq!(reply.addresses(), vec![address]);
        // The alias first and the target after it, which is the order
        // a client reads the chain in.
        assert_eq!(reply.answer_names(), vec!["www.lan.", "printer.lan."]);
        assert_eq!(reply.answer_ttls(), vec![ZONE_TTL, ZONE_TTL]);
    }
}

#[tokio::test]
async fn an_alias_whose_target_the_other_network_holds_is_answered_with_the_alias_alone() {
    // The cross-network case for this record type, and the reason the
    // chase is network-scoped rather than store-wide. Both networks
    // publish `lan`; only beta holds the target; alpha's alias points
    // at it. Alpha must answer its own alias and nothing else -- a
    // chase that reached beta's row would publish another network's
    // address under alpha's name, which is a working connection to
    // somebody else's machine.
    let lab = Lab::new("cname-cross-network").await;
    lab.alias(ALPHA, ALIAS, NAME).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;

    let alpha = served.alpha.reply(ALIAS, RecordType::A).await;
    assert_eq!(
        alpha.header.rcode(),
        NOERROR,
        "not a denial: the alias exists"
    );
    assert_eq!(alpha.header.counts(), (1, 1, 0, 0));
    assert_eq!(alpha.cname_targets(), vec!["printer.lan."]);
    assert!(
        alpha.addresses().is_empty(),
        "alpha answered with an address only beta holds"
    );

    // And beta answers the target on its own account, which is what
    // makes the absence above an isolation result rather than a
    // misconfiguration.
    assert_eq!(
        served.beta.reply(NAME, RecordType::A).await.addresses(),
        vec![BETA_ADDRESS]
    );

    // Beta holds no alias of its own, so the same question there is
    // the ordinary denial.
    assert_eq!(
        served.beta.reply(ALIAS, RecordType::A).await.header.rcode(),
        NXDOMAIN
    );
}

#[tokio::test]
async fn the_same_alias_in_two_networks_is_answered_from_its_own() {
    // One name, two targets, two addresses, each read out of its own
    // network: the two-network assertion this phase requires of
    // anything that answers a name.
    let lab = Lab::new("cname-two-networks").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, "scanner.lan", BETA_ADDRESS).await;
    lab.alias(ALPHA, ALIAS, NAME).await;
    lab.alias(BETA, ALIAS, "scanner.lan").await;

    let served = lab.serve().await;

    let alpha = served.alpha.reply(ALIAS, RecordType::A).await;
    assert_eq!(alpha.cname_targets(), vec!["printer.lan."]);
    assert_eq!(alpha.addresses(), vec![ALPHA_ADDRESS]);

    let beta = served.beta.reply(ALIAS, RecordType::A).await;
    assert_eq!(beta.cname_targets(), vec!["scanner.lan."]);
    assert_eq!(beta.addresses(), vec![BETA_ADDRESS]);
}

#[tokio::test]
async fn a_chase_that_stops_at_a_name_nothing_holds_answers_with_the_alias_alone() {
    // Measured on the reference for a public target and for a
    // non-existent name inside its own domain, with a willing upstream
    // configured and both recording stubs silent
    // (`dns-cname-to-a-name-not-held-answered-alone`): NOERROR with the
    // alias, not NXDOMAIN, not SERVFAIL, and not forwarded.
    let lab = Lab::new("cname-dead-end").await;
    lab.alias(ALPHA, ALIAS, MISSING).await;
    lab.alias(BETA, ALIAS, "www.example.org").await;

    let served = lab.serve().await;

    for (listener, target) in [
        (&served.alpha, "nothing.lan."),
        (&served.beta, "www.example.org."),
    ] {
        let reply = listener.reply(ALIAS, RecordType::A).await;

        assert_eq!(reply.header.rcode(), NOERROR);
        assert!(reply.header.authoritative());
        assert_eq!(reply.header.counts(), (1, 1, 0, 0));
        assert_eq!(reply.cname_targets(), vec![target]);
    }
}

#[tokio::test]
async fn a_chase_is_bounded_at_eight_hops_and_a_loop_answers_with_what_it_gathered() {
    // **Both halves of this are teneral's own and neither compares.**
    // The reference has no small bound -- a thirteen-hop chain came
    // back as fourteen records -- and it never answers a looping chase
    // at all, because a configured loop stops it starting
    // (`dns-cname-loop-refused-at-startup`). Teneral cannot refuse a
    // loop where it is configured: records arrive one at a time over an
    // API, so there is no moment at which the whole graph is in front
    // of a validator. So the bound is a narrowing and the loop's answer
    // is an invention, and both are asserted here rather than left to
    // be discovered.
    let lab = Lab::new("cname-bound").await;

    // Ten hops in alpha, ending at an address record: longer than the
    // bound, so the answer is cut and the address never arrives.
    for hop in 0..10 {
        lab.alias(
            ALPHA,
            &format!("hop{hop}.lan"),
            &format!("hop{}.lan", hop + 1),
        )
        .await;
    }
    lab.record(ALPHA, "hop10.lan", ALPHA_ADDRESS).await;

    // A three-name cycle in beta, which no configuration order could
    // have refused: each of the three writes is legal on its own.
    lab.alias(BETA, "a.lan", "b.lan").await;
    lab.alias(BETA, "b.lan", "c.lan").await;
    lab.alias(BETA, "c.lan", "a.lan").await;

    let served = lab.serve().await;

    let cut = served.alpha.reply("hop0.lan", RecordType::A).await;
    assert_eq!(cut.header.rcode(), NOERROR);
    assert_eq!(cut.header.counts(), (1, 8, 0, 0), "eight hops and no more");
    assert_eq!(
        cut.cname_targets(),
        vec![
            "hop1.lan.",
            "hop2.lan.",
            "hop3.lan.",
            "hop4.lan.",
            "hop5.lan.",
            "hop6.lan.",
            "hop7.lan.",
            "hop8.lan.",
        ]
    );
    assert!(
        cut.addresses().is_empty(),
        "the address at the tenth hop is past the bound"
    );

    // A chain inside the bound still reaches its address, so the cut
    // above is the bound and not a failure to chase.
    let whole = served.alpha.reply("hop7.lan", RecordType::A).await;
    assert_eq!(whole.addresses(), vec![ALPHA_ADDRESS]);

    // And the loop answers with the chain up to the name that closes
    // it: three records, NOERROR, no address. A SERVFAIL would tell an
    // operator that something is wrong and not what.
    let looped = served.beta.reply("a.lan", RecordType::A).await;
    assert_eq!(looped.header.rcode(), NOERROR);
    assert_eq!(looped.header.counts(), (1, 3, 0, 0));
    assert_eq!(
        looped.cname_targets(),
        vec!["b.lan.", "c.lan.", "a.lan."],
        "the chain stops where it returns to a name already in it"
    );
    assert!(looped.addresses().is_empty());
}

#[tokio::test]
async fn an_explicit_alias_query_answers_the_alias_and_chases_nothing() {
    // Measured: "An explicit CNAME query returns the alias alone and
    // chases nothing." A client asking for the alias is asking about
    // the node rather than about what it stands for.
    let lab = Lab::new("cname-explicit").await;
    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        lab.record(network, NAME, address).await;
        lab.alias(network, ALIAS, NAME).await;
    }

    let served = lab.serve().await;

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply(ALIAS, RecordType::CNAME).await;

        assert_eq!(reply.header.rcode(), NOERROR);
        assert_eq!(reply.header.counts(), (1, 1, 0, 0));
        assert_eq!(reply.cname_targets(), vec!["printer.lan."]);
        assert!(reply.addresses().is_empty());
    }

    // And an alias query for a name holding an address is NODATA, the
    // name existing and holding no alias.
    let reply = served.alpha.reply(NAME, RecordType::CNAME).await;
    assert_eq!(reply.header.rcode(), NOERROR);
    assert_eq!(reply.header.counts(), (1, 0, 1, 0));

    // `ANY` at an alias is the other half of the same guard, and the
    // answer table says the same thing about it: everything at the
    // node, which at an alias node is the alias, RFC 1034 section
    // 3.6.2 allowing nothing else there. So it is not chased either,
    // and the address the alias leads to is not in the answer.
    let reply = served.alpha.reply(ALIAS, RecordType::ANY).await;
    assert_eq!(reply.header.rcode(), NOERROR);
    assert_eq!(reply.header.counts(), (1, 1, 0, 0));
    assert_eq!(reply.cname_targets(), vec!["printer.lan."]);
    assert!(reply.addresses().is_empty());
}

#[tokio::test]
async fn an_any_query_answers_every_type_a_name_holds_and_no_record_of_the_zones_own() {
    // `ANY` keeps every record at the node, which is what RFC 1034
    // section 3.6.2 makes it mean and what the answer table says. The
    // arm that answered it as an address was written when an address
    // was the only type a name could hold and said it would be
    // revisited when a second arrived; two have.
    let lab = Lab::new("any").await;
    for (network, address) in [(ALPHA, ALPHA_ADDRESS), (BETA, BETA_ADDRESS)] {
        lab.record(network, NAME, address).await;
        lab.text(network, NAME, &["hello"]).await;
        lab.record(network, SUFFIX, address).await;
    }

    let served = lab.serve().await;

    for (listener, address) in [(&served.alpha, ALPHA_ADDRESS), (&served.beta, BETA_ADDRESS)] {
        let reply = listener.reply(NAME, RecordType::ANY).await;

        assert_eq!(reply.header.rcode(), NOERROR);
        assert!(reply.header.authoritative());
        assert_eq!(reply.header.counts(), (1, 2, 0, 0));
        assert_eq!(reply.addresses(), vec![address]);
        assert_eq!(reply.txt_strings(), vec![vec!["hello".to_owned()]]);

        // And at the apex, which is the arm a reader of that table
        // would expect to behave the other way: the zone's SOA and
        // its NS are answered when they are asked for by name, so an
        // `ANY` there carries what an operator wrote at the apex and
        // nothing of the zone's own.
        let apex = listener.reply(SUFFIX, RecordType::ANY).await;

        assert_eq!(apex.header.rcode(), NOERROR);
        assert_eq!(apex.header.counts(), (1, 1, 0, 0));
        assert_eq!(apex.addresses(), vec![address]);
    }
}

#[tokio::test]
async fn a_text_record_answers_one_string_and_two_in_one_record() {
    // One record holding two character-strings and not two records,
    // which is what RFC 1035 section 3.3.14 specifies and what the
    // reference implementation was measured emitting
    // (`dns-txt-rdata-is-character-strings`).
    let lab = Lab::new("txt").await;
    lab.text(ALPHA, NAME, &["hello"]).await;
    lab.text(BETA, NAME, &["one", "two"]).await;

    let served = lab.serve().await;

    let alpha = served.alpha.reply(NAME, RecordType::TXT).await;
    assert_eq!(alpha.header.rcode(), NOERROR);
    assert!(alpha.header.authoritative());
    assert_eq!(alpha.header.counts(), (1, 1, 0, 0));
    assert_eq!(alpha.txt_strings(), vec![vec!["hello".to_owned()]]);

    let beta = served.beta.reply(NAME, RecordType::TXT).await;
    assert_eq!(
        beta.header.counts(),
        (1, 1, 0, 0),
        "one record, two strings"
    );
    assert_eq!(
        beta.txt_strings(),
        vec![vec!["one".to_owned(), "two".to_owned()]]
    );
    assert_eq!(beta.answer_ttls(), vec![ZONE_TTL]);
}

#[tokio::test]
async fn an_address_query_for_a_name_holding_only_a_text_record_is_nodata() {
    // Measured as NODATA rather than NXDOMAIN, and in a declared
    // authoritative configuration with `aa` set and the zone's SOA in
    // the authority section (`dns-txt-only-name-a-query-is-nodata`).
    // The name exists, so a client is not told to give up on every
    // other type at once.
    let lab = Lab::new("txt-nodata").await;
    lab.text(ALPHA, NAME, &["hello"]).await;
    lab.text(BETA, NAME, &["hello"]).await;

    let served = lab.serve().await;

    for listener in [&served.alpha, &served.beta] {
        let reply = listener.reply(NAME, RecordType::A).await;

        assert_eq!(reply.header.rcode(), NOERROR);
        assert_eq!(reply.header.counts(), (1, 0, 1, 0));
        assert!(reply.header.authoritative());
        assert_eq!(reply.authority_soa().mname.to_ascii(), "lan.");
    }

    // A name nothing holds is still NXDOMAIN, which is what makes the
    // replies above an absence of a type rather than of a name.
    assert_eq!(
        served
            .alpha
            .reply(MISSING, RecordType::A)
            .await
            .header
            .rcode(),
        NXDOMAIN
    );
}

#[tokio::test]
async fn an_underscore_name_is_answered_and_held_by_each_network_separately() {
    // The name the household's certificate renewal needs, as a record
    // name rather than as a host name: accepted in any label and
    // answered unrewritten, which the reference implementation was
    // measured doing for every record type
    // (`dns-underscore-accepted-in-a-configured-record-name`).
    let lab = Lab::new("underscore").await;
    lab.text(ALPHA, "_acme-challenge.lan", &["alpha-token"])
        .await;
    lab.text(BETA, "_acme-challenge.host.lan", &["beta-token"])
        .await;

    let served = lab.serve().await;

    let alpha = served
        .alpha
        .reply("_acme-challenge.lan", RecordType::TXT)
        .await;
    assert_eq!(alpha.txt_strings(), vec![vec!["alpha-token".to_owned()]]);
    assert_eq!(alpha.answer_names(), vec!["_acme-challenge.lan."]);

    // The name a label deeper, which is not beneath the name above --
    // it is the same first label under a different parent -- and which
    // only the second network holds.
    let beta = served
        .beta
        .reply("_acme-challenge.host.lan", RecordType::TXT)
        .await;
    assert_eq!(beta.txt_strings(), vec![vec!["beta-token".to_owned()]]);

    // And neither holds the other's, which is the isolation result on
    // a name shape the validator used to refuse outright.
    assert_eq!(
        served
            .beta
            .reply("_acme-challenge.lan", RecordType::TXT)
            .await
            .header
            .rcode(),
        NXDOMAIN
    );
    assert_eq!(
        served
            .alpha
            .reply("_acme-challenge.host.lan", RecordType::TXT)
            .await
            .header
            .rcode(),
        NXDOMAIN
    );
}

#[tokio::test]
async fn an_operators_alias_wins_over_a_name_a_binding_projects() {
    // The collision the write path cannot refuse, because a projected
    // name is not a row in the record table and the set of them changes
    // without anything being written there. So it is decided on the
    // read path, at the position the query arrives, and the precedence
    // is the one that already held for an address record: an
    // operator's record beats a binding's name. An alias that lost
    // here would be a record an operator configured and no query is
    // ever answered from.
    let lab = Lab::new("cname-over-binding").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.binding(ALPHA, ALPHA_MAC, ALPHA_ADDRESS, LABEL).await;
    lab.alias(ALPHA, ALIAS, NAME).await;

    // Beta reserves the alias's own label, and alpha writes the alias
    // at it: one name, two sources, in two networks, so the answer
    // says which source won as well as which network.
    lab.record(BETA, NAME, BETA_ADDRESS).await;
    lab.binding(BETA, BETA_MAC, BETA_ADDRESS, "www").await;

    let served = lab.serve().await;

    // Beta's binding projects `www.lan` as an address, nothing having
    // taken it there.
    assert_eq!(
        served.beta.reply(ALIAS, RecordType::A).await.addresses(),
        vec![BETA_ADDRESS]
    );

    // Now alpha, where an operator's alias holds the same name. The
    // alias answers and is chased; the binding's projection of the
    // label is not in the reply at all.
    let alpha = served.alpha.reply(ALIAS, RecordType::A).await;
    assert_eq!(alpha.cname_targets(), vec!["printer.lan."]);
    assert_eq!(alpha.addresses(), vec![ALPHA_ADDRESS]);
    assert_eq!(alpha.answer_names(), vec!["www.lan.", "printer.lan."]);
}

/// The one name inside the zone that an operator sends to a resolver
/// instead of answering, and the shape it is named for: the challenge
/// record a certificate authority writes into the public DNS at a name
/// inside a suffix this network otherwise answers for itself.
const FORWARDED: &str = "_acme-challenge.lan";

/// A name beneath it, which the same row covers.
const BENEATH_FORWARDED: &str = "deep.sub._acme-challenge.lan";

/// The same first label under a different parent, which the same row
/// does **not** cover -- the case a reader of the configuration is
/// most likely to assume is covered, and the one the plan originally
/// claimed a row would match.
const BESIDE_FORWARDED: &str = "_acme-challenge.host.lan";

/// A sibling inside the zone that no row covers.
const SIBLING: &str = "sibling.lan";

/// What a stub answers for the forwarded name, so that an answer can
/// be told from a denial by its contents as well as by its code.
const FORWARDED_ANSWER: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 9);

#[tokio::test]
async fn a_forwarded_name_and_every_name_beneath_it_leave_the_box_and_nothing_else_does() {
    // The one change in this front-end that lets a name inside its own
    // zone leave the box, and so the one to test hardest.
    //
    // **There is no reference reply to compare any of this against.**
    // The reference implementation's equivalent configuration was
    // measured being ignored entirely once the suffix is a declared
    // zone (`dns-forward-override-ignored-in-a-declared-zone`), and a
    // teneral zone is a declared zone, so the differential corpus can
    // hold no comparing case for it. What stands in for one is the
    // stub's own record of exactly which names it was asked: every
    // assertion below about a name *not* leaving is read off that
    // list, never inferred from the answer that came back, because a
    // front-end that asked upstream and then denied the name anyway
    // would satisfy every assertion about the answer alone.
    //
    // Neither network forwards anything else: no upstream resolver is
    // configured on either. The exception therefore stands on its own
    // rather than riding on a network that was already recursive,
    // which is also the configuration the household this was built for
    // has -- it is authoritative for twelve zones and forwards to
    // Pi-hole for nothing.
    let lab = Lab::new("forward-name").await;
    let upstream = StubUpstream::answering(FORWARDED, FORWARDED_ANSWER).await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;
    lab.forward(ALPHA, FORWARDED, upstream.address()).await;

    let served = lab.serve().await;

    // The configured name itself leaves, and comes back with the
    // stub's answer rather than with this zone's denial: NOERROR, the
    // upstream's lifetime, and the `aa` bit clear because the answer
    // is somebody else's.
    let forwarded = served.alpha.reply(FORWARDED, RecordType::A).await;
    assert_eq!(forwarded.header.rcode(), NOERROR);
    assert_eq!(forwarded.addresses(), vec![FORWARDED_ANSWER]);
    assert_eq!(forwarded.answer_ttls(), vec![UPSTREAM_TTL]);
    assert!(
        !forwarded.header.authoritative(),
        "a forwarded answer is somebody else's"
    );

    // A name beneath it leaves too, which is the suffix half of the
    // match. The stub holds nothing at that name, so what comes back
    // is the stub's NXDOMAIN -- which is the point: the *answer* is
    // the upstream's to give, and the assertion that matters is the
    // datagram that left.
    let beneath = served.alpha.reply(BENEATH_FORWARDED, RecordType::A).await;
    assert_eq!(beneath.header.rcode(), NXDOMAIN);
    assert!(
        !beneath.header.authoritative(),
        "a denial from the upstream is not this zone's to make authoritatively"
    );

    // A sibling in the same zone does not leave: the zone answers it,
    // authoritatively, with its own SOA saying how long the denial is
    // good for. That is the denial the zone made before any forward
    // rule existed, byte for byte, which is what "no match changes
    // nothing" means.
    let sibling = served.alpha.reply(SIBLING, RecordType::A).await;
    assert_eq!(sibling.header.rcode(), NXDOMAIN);
    assert!(sibling.header.authoritative());
    assert_eq!(sibling.header.counts(), (1, 0, 1, 0));
    assert_eq!(sibling.authority_soa().mname.to_ascii(), "lan.");

    // Nor does the name with the same first label under a different
    // parent, which no row short of one per host can cover. The
    // reference implementation answers it from the zone too
    // (`dns-forward-override-matches-at-label-boundaries`), so this is
    // the one part of the matching rule that does have a measurement
    // behind it.
    let beside = served.alpha.reply(BESIDE_FORWARDED, RecordType::A).await;
    assert_eq!(beside.header.rcode(), NXDOMAIN);
    assert!(beside.header.authoritative());
    assert_eq!(beside.authority_soa().mname.to_ascii(), "lan.");

    // Nor a name the zone holds, which is answered out of the store as
    // it was before any of this.
    let held = served.alpha.reply(NAME, RecordType::A).await;
    assert_eq!(held.addresses(), vec![ALPHA_ADDRESS]);
    assert!(held.header.authoritative());

    // And a name outside every zone is still REFUSED, because this
    // network forwards nothing in general. The exception is an
    // exception and not a switch that turned recursion on.
    let outside = served.alpha.reply(OUTSIDE, RecordType::A).await;
    assert_eq!(outside.header.rcode(), REFUSED);

    // The measurement: exactly the two names that were supposed to
    // leave, and nothing else. An equality and not a `contains`,
    // because what this test is for is the names that are absent.
    assert_eq!(
        upstream.asked(),
        vec![FORWARDED.to_owned(), BENEATH_FORWARDED.to_owned()],
        "the stub upstream was asked about something else"
    );
}

#[tokio::test]
async fn a_name_forwarded_in_one_network_is_not_forwarded_in_the_other() {
    // The isolation half, and the one the plan calls the hole this
    // phase could ship a leak through: two networks publishing the
    // same suffix, with the exception configured in one of them only.
    // A stub per network, so that "beta did not forward it" is read
    // off beta's own stub rather than off beta's answer -- a catalog
    // that had built alpha's forwarder into beta's would show up here
    // as alpha's stub asked twice, and nowhere else.
    let lab = Lab::new("forward-name-isolation").await;
    let alpha_upstream = StubUpstream::answering(FORWARDED, ALPHA_UPSTREAM_ANSWER).await;
    let beta_upstream = StubUpstream::answering(FORWARDED, BETA_UPSTREAM_ANSWER).await;

    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;
    lab.forward(ALPHA, FORWARDED, alpha_upstream.address())
        .await;

    // Beta is given the other stub as an ordinary upstream resolver,
    // which is the harder arrangement: beta *can* forward, so a name
    // it answered out of the zone cannot be mistaken for a name it had
    // nowhere to send. It forwards what it is not authoritative for
    // and this name is inside its own zone.
    lab.resolver(BETA, beta_upstream.address()).await;

    let served = lab.serve().await;

    // Alpha sends it upstream.
    let alpha = served.alpha.reply(FORWARDED, RecordType::A).await;
    assert_eq!(alpha.addresses(), vec![ALPHA_UPSTREAM_ANSWER]);

    // Beta denies it, out of its own zone, authoritatively.
    let beta = served.beta.reply(FORWARDED, RecordType::A).await;
    assert_eq!(beta.header.rcode(), NXDOMAIN);
    assert!(beta.header.authoritative());
    assert_eq!(beta.authority_soa().mname.to_ascii(), "lan.");

    // Both ways round, and then asserted from the stubs: one name at
    // alpha's, nothing at all at beta's. The second is the assertion
    // this test exists for, and it is a measurement of a datagram that
    // was not sent rather than a reading of a reply.
    assert_eq!(alpha_upstream.asked(), vec![FORWARDED.to_owned()]);
    beta_upstream.asked_nothing();
}

#[tokio::test]
async fn a_name_that_merely_ends_in_a_forwarded_names_labels_is_not_forwarded() {
    // The label boundary, which is the whole of the matching rule and
    // is hickory's own routing rather than a comparison this crate
    // makes: a query reaches the deepest entry its label walk finds,
    // so `notchallenge.lan` never reaches an entry at `challenge.lan`.
    // Measured on the reference implementation in the configuration
    // where it consults an override at all
    // (`dns-forward-override-matches-at-label-boundaries`).
    let lab = Lab::new("forward-name-boundary").await;
    let upstream = StubUpstream::answering("challenge.lan", FORWARDED_ANSWER).await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;
    lab.forward(ALPHA, "challenge.lan", upstream.address())
        .await;

    let served = lab.serve().await;

    let covered = served.alpha.reply("challenge.lan", RecordType::A).await;
    assert_eq!(covered.addresses(), vec![FORWARDED_ANSWER]);

    // The same characters, one label longer, and a different name.
    let not_covered = served.alpha.reply("notchallenge.lan", RecordType::A).await;
    assert_eq!(not_covered.header.rcode(), NXDOMAIN);
    assert!(not_covered.header.authoritative());

    assert_eq!(upstream.asked(), vec!["challenge.lan".to_owned()]);
}

#[tokio::test]
async fn one_name_forwarded_to_two_resolvers_reaches_both_of_them() {
    // Two rows for one name are two places to ask, not two exceptions:
    // the catalog registers one entry per name built from every row of
    // it, so what this notices is a loop over the rows, which would
    // have left the name reaching only the resolver with the highest
    // address and the other stub asked nothing at all.
    //
    // Both stubs seeing the query is the library's own concurrency --
    // its resolver sends to two name servers at once by default -- so
    // this asserts a behaviour of a dependency as well as one of ours.
    // That is deliberate rather than overlooked: the assertion that
    // distinguishes "both rows were used" from "the last row was used"
    // is that *neither* list is empty, and a dependency that changed
    // to asking them in sequence would fail here and say so rather
    // than quietly weakening the test.
    let lab = Lab::new("forward-name-two-resolvers").await;
    let first = StubUpstream::answering(FORWARDED, FORWARDED_ANSWER).await;
    let second = StubUpstream::answering(FORWARDED, FORWARDED_ANSWER).await;

    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;
    for address in [first.address(), second.address()] {
        lab.forward(ALPHA, FORWARDED, address).await;
    }

    let served = lab.serve().await;

    let reply = served.alpha.reply(FORWARDED, RecordType::A).await;
    assert_eq!(reply.addresses(), vec![FORWARDED_ANSWER]);

    for stub in [&first, &second] {
        assert_eq!(
            stub.asked(),
            vec![FORWARDED.to_owned()],
            "one of the two resolvers configured for {FORWARDED} was not reached"
        );
    }
}

#[tokio::test]
async fn the_apex_answers_an_ns_naming_a_host_the_zone_answers_an_address_for() {
    // The two halves of the apex NS, and they are not the same kind of
    // claim. The NS record *compares*: a declared authoritative zone
    // on the reference implementation answers its apex with an NS
    // built from the server's own name
    // (`dns-authoritative-apex-ns-follows-the-auth-server-name`), and
    // this is that record arrived at by derivation rather than by
    // configuration. The address record **diverges, deliberately**:
    // the reference publishes an apex NS naming a host inside its own
    // zone and then answers NXDOMAIN for that host
    // (`dns-authoritative-zone-does-not-answer-for-its-own-ns`), so
    // its delegation is lame by construction, and answering for the
    // host the query already reached is an improvement rather than a
    // reproduction.
    let lab = Lab::new("apex-ns").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;

    for listener in [&served.alpha, &served.beta] {
        let ns = listener.reply(SUFFIX, RecordType::NS).await;

        assert_eq!(ns.header.rcode(), NOERROR);
        assert!(ns.header.authoritative());
        assert_eq!(ns.header.counts(), (1, 1, 0, 0));
        assert_eq!(ns.answer_names(), vec!["lan."]);
        assert_eq!(ns.answer_ttls(), vec![ZONE_TTL]);
        match &ns.message.answers[0].data {
            RData::NS(name) => assert_eq!(name.to_ascii(), "ns.lan."),
            other => panic!("the apex answered {other:?} rather than an NS"),
        }

        // And the name it gives answers an address: the interface the
        // query arrived on, which is the same address this network's
        // clients are told is their resolver. Both networks, because
        // both are served on that interface and the record is derived
        // rather than configured -- there is no row either network
        // could be missing.
        let address = listener.reply("ns.lan", RecordType::A).await;
        assert_eq!(address.header.rcode(), NOERROR);
        assert!(address.header.authoritative());
        assert_eq!(address.addresses(), vec![SERVER_ADDRESS]);
        assert_eq!(address.answer_names(), vec!["ns.lan."]);

        // A type that name does not hold is NODATA rather than a
        // denial, because the name does exist.
        let text = listener.reply("ns.lan", RecordType::TXT).await;
        assert_eq!(text.header.rcode(), NOERROR);
        assert_eq!(text.header.counts(), (1, 0, 1, 0));
    }
}

#[tokio::test]
async fn a_record_an_operator_wrote_at_the_name_servers_name_wins_over_the_derived_one() {
    // The precedence every other name in the zone has, applied to the
    // one name this handler derives an address for. An operator's
    // record beats the derivation, because the alternative is a record
    // an operator configured that no query is ever answered from --
    // which is the silent drop this project's premises start from. The
    // apex's own NS and SOA are not like this and cannot be: the store
    // holds no NS and no SOA type, so there is nothing of an
    // operator's at the apex to lose.
    let lab = Lab::new("apex-ns-override").await;
    lab.record(ALPHA, "ns.lan", ALPHA_ADDRESS).await;

    let served = lab.serve().await;

    // Alpha answers what the operator wrote.
    let configured = served.alpha.reply("ns.lan", RecordType::A).await;
    assert_eq!(configured.addresses(), vec![ALPHA_ADDRESS]);

    // Beta, which holds no such record, answers the derived address --
    // so one test says both that the derivation is there and that it
    // yields.
    let derived = served.beta.reply("ns.lan", RecordType::A).await;
    assert_eq!(derived.addresses(), vec![SERVER_ADDRESS]);

    // The apex NS names the same host in both, because it is derived
    // from the suffix and an operator cannot write one.
    for listener in [&served.alpha, &served.beta] {
        let ns = listener.reply(SUFFIX, RecordType::NS).await;
        match &ns.message.answers[0].data {
            RData::NS(name) => assert_eq!(name.to_ascii(), "ns.lan."),
            other => panic!("the apex answered {other:?} rather than an NS"),
        }
    }
}

#[tokio::test]
async fn a_client_that_asks_for_the_name_servers_label_is_not_answered_with() {
    // The collision at this name that a stranger can cause. A network
    // that accepts client names takes the label out of option 12 of an
    // unauthenticated DHCPv4 packet, and the label `ns` would
    // otherwise project `ns.lan` on to the client's own address --
    // under the name this zone publishes as its name server, so a
    // resolver that followed the delegation would arrive at the
    // client. The store publishes no projection at a label a zone
    // derives a name from, forwards or backwards, and this is that
    // seen from the wire.
    let lab = Lab::new("apex-ns-client-name").await;
    for network in [ALPHA, BETA] {
        lab.accept_client_names(network).await;
    }
    lab.lease(ALPHA, ALPHA_MAC, ALPHA_ADDRESS, "ns").await;
    lab.lease(BETA, BETA_MAC, BETA_ADDRESS, LABEL).await;

    let served = lab.serve().await;

    // The derived address, not the client's.
    let address = served.alpha.reply("ns.lan", RecordType::A).await;
    assert_eq!(address.addresses(), vec![SERVER_ADDRESS]);
    assert!(address.header.authoritative());

    // And nothing backwards either, which is the half a front-end
    // guarding only the forward path would have left: a PTR naming
    // the client `ns.lan` is the answer an access-control list reads.
    let back = served
        .alpha
        .reply(&reverse(ALPHA_ADDRESS), RecordType::PTR)
        .await;
    assert_eq!(back.header.rcode(), NXDOMAIN);
    assert!(back.ptr_names().is_empty(), "{:?}", back.ptr_names());

    // Beta's client asked for an ordinary label and has it, both ways
    // round -- so what is asserted above is this one label and not a
    // client's name going unanswered.
    let beta = served.beta.reply(NAME, RecordType::A).await;
    assert_eq!(beta.addresses(), vec![BETA_ADDRESS]);
    let beta_back = served
        .beta
        .reply(&reverse(BETA_ADDRESS), RecordType::PTR)
        .await;
    assert_eq!(beta_back.ptr_names(), vec!["printer.lan."]);
}

#[tokio::test]
async fn a_record_that_says_nothing_about_an_address_leaves_the_derived_one() {
    // The precedence at this name was all or nothing, and a record of
    // a type that holds no address took it: a text record at `ns.lan`
    // left an address query answering NODATA while the apex went on
    // naming `ns.lan` as the zone's name server -- the lame
    // delegation the derived record exists to avoid, caused by a
    // record that was not about addresses at all.
    let lab = Lab::new("apex-ns-text").await;
    lab.text(ALPHA, "ns.lan", &["a note about the resolver"])
        .await;

    let served = lab.serve().await;

    // The address is derived as it is where nothing holds the name.
    let address = served.alpha.reply("ns.lan", RecordType::A).await;
    assert_eq!(address.addresses(), vec![SERVER_ADDRESS]);

    // And the operator's record still answers its own type, which is
    // what says the derived address joined the answer rather than
    // replacing what was there.
    let text = served.alpha.reply("ns.lan", RecordType::TXT).await;
    assert_eq!(
        text.txt_strings(),
        vec![vec!["a note about the resolver".to_owned()]]
    );

    // Everything, which for this name is both.
    let any = served.alpha.reply("ns.lan", RecordType::ANY).await;
    assert_eq!(any.addresses(), vec![SERVER_ADDRESS]);
    assert_eq!(any.message.answers.len(), 2);

    // Beta holds no record there and answers the derived address, so
    // one test says both that the derivation is reached and that the
    // record above did not remove it.
    let derived = served.beta.reply("ns.lan", RecordType::A).await;
    assert_eq!(derived.addresses(), vec![SERVER_ADDRESS]);
}

#[tokio::test]
async fn an_alias_at_the_name_servers_name_is_answered_alone() {
    // The one shape the derived address is not added to. RFC 1034
    // section 3.6.2 allows nothing beside a CNAME, so an address added
    // at an aliased name would publish a node no resolver should be
    // sent to -- and the chase already answers the question, through
    // the alias, with an address.
    //
    // It is a configuration RFC 2181 section 10.3 forbids an NS record
    // to point at, and this answers it rather than correcting it:
    // `docs/dns.md` says so, where an operator reads it.
    let lab = Lab::new("apex-ns-alias").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.alias(ALPHA, "ns.lan", NAME).await;

    let served = lab.serve().await;

    // An address query is chased, and the address it arrives at is the
    // alias target's rather than this server's.
    let chased = served.alpha.reply("ns.lan", RecordType::A).await;
    assert_eq!(chased.answer_names(), vec!["ns.lan.", "printer.lan."]);
    assert_eq!(chased.addresses(), vec![ALPHA_ADDRESS]);

    // `ANY` is where the node's shape is decided, because an alias is
    // not chased for it -- RFC 1034 section 3.6.2 makes `ANY` at an
    // alias node mean the alias. So this is the query that would
    // publish a CNAME and an address at one name if the derived
    // address joined an aliased answer, and it is the one an address
    // query cannot assert: that one returns before this is reached.
    let any = served.alpha.reply("ns.lan", RecordType::ANY).await;
    assert_eq!(any.answer_names(), vec!["ns.lan."]);
    assert_eq!(any.message.answers.len(), 1);
    assert!(
        any.addresses().is_empty(),
        "an address was published beside an alias: {:?}",
        any.addresses()
    );
}

#[tokio::test]
async fn the_name_the_apex_ns_gives_reverses_to_nothing() {
    // The asymmetry this phase documented, asserted rather than
    // described. The forward side derives `ns.<suffix>` for every zone
    // a network publishes; the reverse side derives nothing, because a
    // network publishing both `lan` and `guest.lan` would derive two
    // such names with equal claim on the one address and there is no
    // row to choose between them. A test that asked only the forward
    // question would leave which way round that is unasserted.
    let lab = Lab::new("apex-ns-reverse").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;

    let served = lab.serve().await;

    // Forward, so that the absence below is an absence in one
    // direction and not a zone that answers nothing.
    let forward = served.alpha.reply("ns.lan", RecordType::A).await;
    assert_eq!(forward.addresses(), vec![SERVER_ADDRESS]);

    // And back. The prefix is this interface's, so this daemon is the
    // authority that says there is no name here -- the answer, rather
    // than a gap something else might fill.
    let back = served
        .alpha
        .reply(&reverse(SERVER_ADDRESS), RecordType::PTR)
        .await;

    assert!(back.header.authoritative());
    assert_eq!(back.header.rcode(), NXDOMAIN);
    assert!(back.ptr_names().is_empty(), "{:?}", back.ptr_names());
}

#[tokio::test]
async fn the_names_a_zone_derives_fit_the_room_the_store_leaves() {
    let lab = Lab::new("apex-derived-room").await;

    // The longest suffix the store accepts, built from the room the
    // store says it leaves rather than from a number written out
    // here. A length octet per label and the root's zero are the whole
    // of the arithmetic, so a two-character label costs three octets
    // and the first one carries whatever is left over.
    //
    // Derived and not restated, because that is what makes this a test
    // of the bound rather than of one suffix: a bound that left too
    // little room moves this test's own input with it, and the name
    // built below then cannot have `hostmaster.` put in front of it.
    let room = 255 - teneral_store::DERIVED_NAME_OCTETS;
    let longest = format!(
        "{}{}",
        "a".repeat((room - 1) % 3),
        vec!["aa"; (room - 1) / 3].join(".")
    );
    assert_eq!(
        longest
            .split('.')
            .map(|label| label.len() + 1)
            .sum::<usize>()
            + 1,
        room,
        "the test's own arithmetic, before it asserts anything else"
    );

    lab.zone(ALPHA, &longest).await;

    // Building the catalog is what puts `hostmaster.` and `ns.` in
    // front of that suffix, and a name over the limit cannot be built
    // at all. So this is the test that fails if the room the store
    // leaves is ever too little, or if a name longer than
    // `hostmaster.` is derived here without widening it -- rather than
    // an interface that stops being served for a zone the API took.
    catalog_for(&lab.store(), ALPHA, SERVER_ADDRESS, prefix())
        .await
        .expect("a catalog for the longest zone the store accepts");
}

#[tokio::test]
async fn a_reverse_zones_apex_answers_no_ns_where_a_forward_zones_does() {
    // The reverse half of the apex NS, which is that there is none.
    // A forward zone's NS is `ns.` in front of a suffix an operator
    // configured; a reverse zone has no configured suffix and no row
    // of any kind, so the only name an NS here could give would be
    // borrowed from one of the network's forward zones -- a claim
    // about which of them speaks for this address space that nobody
    // has made. It is also what keeps the denials below carrying an
    // empty authority section, which is the shape the reference
    // implementation was measured emitting
    // (`dns-reverse-from-a-lease-and-a-record`).
    let lab = Lab::new("reverse-apex-ns").await;
    lab.record(ALPHA, NAME, ALPHA_ADDRESS).await;
    lab.record(BETA, NAME, BETA_ADDRESS).await;

    let served = lab.serve().await;

    for listener in [&served.alpha, &served.beta] {
        for rtype in [RecordType::NS, RecordType::SOA] {
            let reply = listener.reply("0.0.10.in-addr.arpa", rtype).await;

            assert_eq!(reply.header.rcode(), NOERROR);
            assert_eq!(reply.header.counts(), (1, 0, 0, 0), "{rtype}");
        }

        // And a denial below it still carries nothing in its authority
        // section, an NS there being the way this would have leaked
        // into every reverse answer.
        let denial = listener
            .reply(&reverse(Ipv4Addr::new(10, 0, 0, 99)), RecordType::PTR)
            .await;
        assert_eq!(denial.header.rcode(), NXDOMAIN);
        assert_eq!(denial.header.counts(), (1, 0, 0, 0));
    }
}
