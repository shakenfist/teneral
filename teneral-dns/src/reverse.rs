//! What an address is called, and what never leaves the box to find
//! out.
//!
//! Two handlers, one rule each, and the catalog's own routing is what
//! decides which of them a query reaches.
//!
//! [`ReverseZoneHandler`] answers the reverse name space of the prefix
//! the arrival interface carries. Every address in it is answered from
//! the store and **none** of them is forwarded, whether anything holds
//! the address or not: an address nothing holds is an authoritative
//! denial, which is the same shape a forward miss has. That is stronger
//! than either configuration the reference implementation offers. By
//! default it *forwards* a reverse query for an address inside its own
//! served prefix that it holds no record for -- one datagram out, an
//! NXDOMAIN back (`dns-reverse-for-an-unheld-own-address-is-forwarded`)
//! -- which tells whoever the upstream is which of one's own addresses
//! are unused, one query at a time. Its own suppression stops that only
//! by refusing RFC1918 reverse queries wholesale
//! (`dns-private-reverse-forwarded-unless-refused`). This daemon needs
//! neither, because the interface tells it which addresses are its own.
//!
//! [`PrivateReverseZoneHandler`] is what is left over: the private,
//! shared and link-local spaces that are *not* this interface's. A
//! reverse query for one of them can only be answered by whoever runs
//! that network, so asking an upstream resolver cannot produce an
//! answer worth having and does tell that resolver about addressing it
//! has no business knowing. Denied locally, nothing sent.
//!
//! # Why the denials carry no SOA, and no NS either
//!
//! A forward denial carries the zone's SOA, because a teneral zone is a
//! resource an operator created and the SOA says how long the denial is
//! good for. A reverse zone is not: nobody configured it, there is no
//! row for it, and so there is no suffix, no TTL and no position in the
//! store's order to derive one from. Inventing an SOA would be
//! inventing a fact about a zone, so a reverse denial is an
//! authoritative NXDOMAIN with an empty authority section -- which is
//! also the shape the reference implementation was measured emitting
//! for the same question (`dns-reverse-from-a-lease-and-a-record`).
//!
//! The same argument covers the apex NS a forward zone now derives.
//! There it is `ns.` in front of the suffix an operator configured;
//! here there is no such suffix, and a name borrowed from one of the
//! network's forward zones would be a claim about which of them speaks
//! for this address space that nobody has made. Both apexes below
//! therefore answer SOA and NS the same way: with nothing.

use std::sync::Arc;

use hickory_server::proto::op::ResponseCode;
use hickory_server::proto::rr::rdata::PTR;
use hickory_server::proto::rr::{LowerName, Name, RData, Record, RecordType, TSigResponseContext};
use hickory_server::server::{Request, RequestInfo};
use hickory_server::zone_handler::{
    AuthLookup, AxfrPolicy, LookupControlFlow, LookupError, LookupOptions, ZoneHandler, ZoneType,
};
use teneral_store::{BindingStore, NameOrigin, ReadHandle};

use crate::error::Result;
use crate::handler::{answered, fqdn, inside, no_data, nx_domain, zone_ttl};
use crate::prefix::{Prefix, address_of};

/// The reverse name space of one served interface's prefix.
///
/// Built per served interface rather than per zone, because the prefix
/// is the interface's and not an operator's: an interface has an
/// address and a mask, so which addresses are this network's own is
/// observed rather than configured, and there is nothing in the store
/// that could be wrong about it.
pub struct ReverseZoneHandler {
    /// The store every answer is read from.
    store: Arc<dyn BindingStore>,
    /// The network this handler answers for, and the only one it can.
    network: String,
    /// The addresses the arrival interface serves.
    prefix: Prefix,
    /// The reverse zone covering that prefix, which the trait hands out
    /// by reference and so has to be held rather than derived.
    origin: LowerName,
}

impl ReverseZoneHandler {
    /// A handler answering the reverse names of `prefix` out of `store`.
    pub fn new(store: Arc<dyn BindingStore>, network: &str, prefix: Prefix) -> Result<Self> {
        Ok(Self {
            store,
            network: network.to_owned(),
            prefix,
            origin: prefix.reverse_zone()?,
        })
    }

    /// Which network this handler answers for.
    pub fn network(&self) -> &str {
        &self.network
    }

    /// The prefix whose reverse names it answers.
    pub fn prefix(&self) -> Prefix {
        self.prefix
    }

    /// The answer to one reverse query, or the reason the store could
    /// not be asked.
    ///
    /// Separated from the trait method for [`crate::handler`]'s reason:
    /// the fallible reads are written once with `?`, and the one place a
    /// store failure becomes a response code is visible on its own.
    async fn answer(
        &self,
        name: &LowerName,
        rtype: RecordType,
    ) -> Result<LookupControlFlow<AuthLookup>> {
        // The apex, asked for the records a zone keeps about itself.
        // Answered empty rather than with a derived SOA *or a derived
        // NS*, for the reason this module's documentation gives -- and
        // this arm is also the route the catalog takes to build the
        // authority section of every denial below, which is why the
        // empty answer here is what makes those denials carry an empty
        // authority section instead of a warning in the log.
        //
        // The NS is the half worth spelling out, because the forward
        // side now derives one. A forward zone's apex NS is
        // `ns.<suffix>`, built from the suffix an operator configured;
        // a reverse zone has no suffix an operator configured and no
        // row of any kind, so there is no name to build one from and
        // the only candidate would be a name borrowed from one of the
        // network's forward zones -- a claim about which of them speaks
        // for this address space, which nobody made. It would also
        // change the bytes of the denials below: the empty authority
        // section they carry is the shape the reference implementation
        // was measured emitting for the same question
        // (`dns-reverse-from-a-lease-and-a-record`), and an NS here
        // would be an authority record in every one of them.
        //
        // Deliberately not `ANY`: the apex of the reverse zone of a /32
        // is itself an address name, and a client asking that name for
        // everything should be told the PTR.
        if name == &self.origin && matches!(rtype, RecordType::SOA | RecordType::NS) {
            return Ok(answered(Vec::new()));
        }

        // A name in this zone that is not an address at all. Nothing
        // holds it, and the name came out of a packet, so it is denied
        // rather than reported.
        let Some(address) = address_of(name) else {
            return Ok(nx_domain());
        };

        // An address this zone covers but this interface does not
        // serve, which happens when the prefix is not cut at an octet
        // boundary. Denied here too, and never forwarded:
        // [`Prefix::reverse_zone`] says why that trade is the
        // conservative one.
        if !self.prefix.contains(address) {
            return Ok(nx_domain());
        }

        let mut view = self.store.read().await?;
        let Some(held) = view.published_address(&self.network, address).await? else {
            // Inside our own prefix and held by nothing: an
            // authoritative denial, decided here. This is the case the
            // reference implementation forwards by default, and the one
            // decision worth stating as a divergence rather than an
            // implementation detail -- there is nowhere else the answer
            // could come from, so asking anywhere else only publishes
            // which of this network's addresses are free.
            return Ok(nx_domain());
        };

        // `ANY` is answered as `PTR` and not as everything, which is the
        // same ruling the forward side makes about `A`: a name below
        // this apex holds one kind of thing, so the two answers are the
        // same answer.
        if !matches!(rtype, RecordType::PTR | RecordType::ANY) {
            return Ok(no_data());
        }

        // The lifetime is the origin's, exactly as it is forwards, and
        // it is the same answer rather than a second derivation of it:
        // the probe returns the forward answer, so the record a reverse
        // query gets and the record a forward query gets cannot carry
        // different lifetimes for one fact. A name from a lease may stop
        // being true at any moment, so nothing may cache it; a name an
        // operator wrote changes when that operator changes it.
        let ttl = match held.origin {
            NameOrigin::Lease => 0,
            NameOrigin::StaticRecord | NameOrigin::Binding => {
                publishing_ttl(view.as_mut(), &self.network, &held.name).await?
            }
        };

        Ok(answered(vec![Record::from_rdata(
            Name::from(name.clone()),
            ttl,
            RData::PTR(PTR(fqdn(&held.name)?)),
        )]))
    }
}

#[async_trait::async_trait]
impl ZoneHandler for ReverseZoneHandler {
    /// Primary. The prefix is this interface's, so the addresses in it
    /// are this network's own name space and this daemon is the only
    /// thing that can say what they are called. That is what puts the
    /// `aa` bit on the answer, and on the denial.
    fn zone_type(&self) -> ZoneType {
        ZoneType::Primary
    }

    /// Denied, as everywhere here: a transfer of this zone would hand
    /// out the whole of one network's addressing to whoever asked.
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
        match self.answer(name, rtype).await {
            Ok(flow) => flow,
            Err(error) => {
                // SERVFAIL rather than a denial, for the reason the
                // forward handler gives: "this does not exist" and "I
                // could not find out" are different statements and only
                // one of them is true.
                tracing::warn!(
                    network = %self.network,
                    prefix = %format!("{}/{}", self.prefix.network(), self.prefix.length()),
                    %name,
                    %rtype,
                    %error,
                    "answering SERVFAIL: the store would not answer"
                );
                LookupControlFlow::Continue(Err(LookupError::from(ResponseCode::ServFail)))
            }
        }
    }

    async fn search(
        &self,
        request: &Request,
        lookup_options: LookupOptions,
    ) -> (LookupControlFlow<AuthLookup>, Option<TSigResponseContext>) {
        let request_info = match request.request_info() {
            Ok(info) => info,
            Err(error) => return (LookupControlFlow::Break(Err(error)), None),
        };

        let name = request_info.query.name();
        let rtype = request_info.query.query_type();

        if rtype == RecordType::AXFR {
            return (
                LookupControlFlow::Break(Err(LookupError::from(ResponseCode::Refused))),
                None,
            );
        }

        (
            self.lookup(name, rtype, Some(&request_info), lookup_options)
                .await,
            None,
        )
    }

    async fn nsec_records(
        &self,
        _name: &LowerName,
        _lookup_options: LookupOptions,
    ) -> LookupControlFlow<AuthLookup> {
        // DNSSEC is absent from this tree rather than switched off.
        LookupControlFlow::Continue(Ok(AuthLookup::Empty))
    }

    fn metrics_label(&self) -> &'static str {
        "teneral-reverse"
    }
}

/// The private, shared and link-local reverse space that is not this
/// interface's.
///
/// One instance per zone, each registered at the one name it answers
/// for, and it answers one thing: the name does not exist. There is no
/// store read, because there is nothing to read -- an address in one of
/// these ranges that this interface serves is covered by
/// [`ReverseZoneHandler`] at a longer name, which the catalog reaches
/// first.
///
/// The denial is the whole of the equivalent of the reference
/// implementation's own suppression, and it is narrower in exactly the
/// place that matters: that suppression covers the server's own prefix
/// too and is safe only because an address it holds data for is
/// answered from that data first
/// (`dns-private-reverse-forwarded-unless-refused`). Here the prefix is
/// known from the interface, so the two rules do not overlap and
/// neither of them leaks the addressing plan.
pub struct PrivateReverseZoneHandler {
    /// The one reverse zone this instance answers for.
    origin: LowerName,
}

impl PrivateReverseZoneHandler {
    /// A handler denying every name under `origin`.
    pub fn new(origin: LowerName) -> Self {
        Self { origin }
    }
}

#[async_trait::async_trait]
impl ZoneHandler for PrivateReverseZoneHandler {
    /// Primary, so the denial carries the `aa` bit: the reference
    /// implementation's own suppressed answer was measured carrying it,
    /// and a daemon whose business is private address space is as much
    /// of an authority for "nothing here is called anything" as
    /// anything a client could ask instead.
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
        // The apex asked about itself, which is the route the catalog
        // takes to the authority section of the denial below. Empty, so
        // the denial carries no SOA and no warning is logged for a
        // missing one -- and no NS either, which the forward side does
        // derive: there is nothing here an NS could name. This handler
        // answers for address space that is explicitly *not* this
        // interface's, so the one thing it could honestly say about a
        // name server is that it is not one.
        if name == &self.origin && matches!(rtype, RecordType::SOA | RecordType::NS) {
            return answered(Vec::new());
        }

        nx_domain()
    }

    async fn search(
        &self,
        request: &Request,
        lookup_options: LookupOptions,
    ) -> (LookupControlFlow<AuthLookup>, Option<TSigResponseContext>) {
        let request_info = match request.request_info() {
            Ok(info) => info,
            Err(error) => return (LookupControlFlow::Break(Err(error)), None),
        };

        let name = request_info.query.name();
        let rtype = request_info.query.query_type();

        if rtype == RecordType::AXFR {
            return (
                LookupControlFlow::Break(Err(LookupError::from(ResponseCode::Refused))),
                None,
            );
        }

        (
            self.lookup(name, rtype, Some(&request_info), lookup_options)
                .await,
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
        "teneral-private-reverse"
    }
}

/// How long a resolver may cache the name `name`, as the zone that
/// publishes it says.
///
/// The publishing zone is the most specific of the network's zones the
/// name falls inside, which is the same rule the catalog's own routing
/// applies to a query name and the same one the forward handler applies
/// when it decides which zone a record moved. The store returns a
/// network's zones most specific first, so the first match is the
/// publisher.
///
/// A name no zone publishes gets nought, which cannot arise from a row
/// this store wrote -- a record outside every zone is refused on the way
/// in -- and is the safe reading if it ever does: a name whose zone
/// cannot be found is a name whose lifetime nobody can vouch for.
async fn publishing_ttl(view: &mut dyn ReadHandle, network: &str, name: &str) -> Result<u32> {
    let zones = view.zones(network).await?;

    Ok(zones
        .iter()
        .find(|zone| inside(name, &zone.suffix))
        .map_or(0, zone_ttl))
}
