//! One network's zone, answered from the binding store.
//!
//! This is the whole of the argument that the DNS front-end holds no
//! per-network state of its own: [`StoreZoneHandler`] implements
//! hickory's `ZoneHandler` directly over a handle on the store, so a
//! query is a store read and there is nothing in this process that can
//! be out of date with respect to what an operator configured. A name
//! projected from a lease is answered from the lease at the instant
//! the query arrives, and a lease revoked through the control API
//! stops being answered on the very next query -- with nothing to
//! invalidate and no subscription that has to be healthy for the
//! answer to be right.
//!
//! # What a query costs
//!
//! One view of the store, opened when the query arrives and dropped
//! when the answer is built, and two or three questions put to it. The
//! view is what makes the answers to those questions agree with each
//! other: a reply assembled from independent reads could carry a name
//! from before a change and a lifetime from after it, and nothing in
//! the bytes would say so.
//!
//! # What it does not re-derive
//!
//! A static record's name is asked for in full, and a name projected
//! from a binding or a lease is a label inside a zone; both are the
//! same question to the store, which applies the precedence between
//! the three sources and reports which one the answer came from. So
//! the order -- an operator's record over a binding's name over a
//! lease's, and between two leases the one that got there first -- is
//! not written again here. It is the one piece of reasoning that would
//! otherwise exist in two crates and be wrong in one of them.

use std::sync::Arc;

use hickory_server::proto::op::ResponseCode;
use hickory_server::proto::rr::rdata::{A, SOA};
use hickory_server::proto::rr::{LowerName, Name, RData, Record, RecordType, TSigResponseContext};
use hickory_server::server::{Request, RequestInfo};
use hickory_server::zone_handler::{
    AuthLookup, AxfrPolicy, LookupControlFlow, LookupError, LookupOptions, LookupRecords,
    ZoneHandler, ZoneTransfer, ZoneType,
};
use teneral_store::{BindingStore, NameAnswer, NameOrigin, ReadHandle, Zone};

use crate::error::{Error, Result};

/// How often a secondary would be told to ask again, in seconds.
///
/// One of four fixed values rather than four columns, and fixed
/// because nothing consumes them: zone transfer is denied, there is no
/// secondary and there is no notify, so these are fields of a record
/// that has to be well-formed rather than parameters anybody tunes.
/// The numbers are the ones a declared authoritative zone on the
/// reference implementation was observed emitting, because a measured
/// value and an invented one cost the same and only one of them has a
/// row. A zone that one day needs them tunable gains columns then,
/// driven by the consumer that asked.
const SOA_REFRESH: i32 = 1200;

/// How soon a secondary would retry a refresh that failed, in seconds.
const SOA_RETRY: i32 = 180;

/// How long a secondary would serve the zone without reaching the
/// primary, in seconds.
const SOA_EXPIRE: i32 = 1_209_600;

/// The negative-caching lifetime the SOA advertises, in seconds.
const SOA_MINIMUM: u32 = 600;

/// The label put in front of a zone's suffix to make the mail-box name
/// in its SOA.
const HOSTMASTER: &str = "hostmaster";

/// One network's zone, answered out of the binding store.
///
/// Built per zone and per network, and registered in that network's
/// own catalog at the zone's suffix. The network is a field rather
/// than a parameter of the lookup because the socket a datagram
/// arrived on is what chose this handler: an interface belongs to
/// exactly one network and the store refuses a second claim on it, so
/// there is no step between the datagram and this struct in which a
/// network could be chosen wrongly.
pub struct StoreZoneHandler {
    /// The store every answer is read from.
    store: Arc<dyn BindingStore>,
    /// The network this handler answers for, and the only one it can.
    network: String,
    /// The zone's suffix as the store spells it: lower case, with no
    /// trailing dot. Held beside `origin` because it is what the store
    /// is asked about, and converting a wire name back on every query
    /// would be a second spelling to keep in step.
    suffix: String,
    /// The same suffix as a name on the wire, which the trait hands out
    /// by reference and so has to be held rather than derived.
    origin: LowerName,
    /// The apex, which is both the zone's own name and the primary name
    /// server named in its SOA.
    apex: Name,
    /// `hostmaster.` in front of the apex: the SOA's mail box.
    hostmaster: Name,
}

impl StoreZoneHandler {
    /// A handler answering `zone` out of `store`.
    ///
    /// The zone is taken as a value read from the store rather than as
    /// a bare suffix, so a caller cannot build a handler for a zone
    /// that does not exist. Nothing is copied out of the row and kept:
    /// everything an answer carries beyond the suffix is either
    /// derived here or read again per query.
    pub fn new(store: Arc<dyn BindingStore>, zone: &Zone) -> Result<Self> {
        let apex = fqdn(&zone.suffix)?;
        let hostmaster = fqdn(&format!("{HOSTMASTER}.{}", zone.suffix))?;

        Ok(Self {
            store,
            network: zone.network.clone(),
            suffix: zone.suffix.clone(),
            origin: LowerName::new(&apex),
            apex,
            hostmaster,
        })
    }

    /// Which network this handler answers for.
    pub fn network(&self) -> &str {
        &self.network
    }

    /// The zone's suffix, as the store holds it.
    pub fn suffix(&self) -> &str {
        &self.suffix
    }

    /// The answer to one query, or the reason the store could not be
    /// asked.
    ///
    /// Separated from the trait method so that the fallible reads are
    /// written once with `?` and the one place a store failure becomes
    /// a response code is visible in isolation. Nothing a stranger can
    /// put in a packet reaches that path: a name that is not a name, a
    /// name nothing holds and a type a name does not carry are all
    /// `Ok` here, and differ only in which response code they carry.
    async fn answer(
        &self,
        name: &LowerName,
        rtype: RecordType,
    ) -> Result<LookupControlFlow<AuthLookup>> {
        // Mutable although nothing here writes, and the reason is the
        // trait being implemented. `ZoneHandler`'s methods are `async
        // fn` behind boxed futures that hickory requires to be `Send`,
        // and a view of the store is `Send` without being `Sync` -- a
        // view costs the store a thread and belongs to one owner. So a
        // `&dyn ReadHandle` held across an await is not `Send` and the
        // future will not compile, where a `&mut dyn ReadHandle` is.
        // Unique access rather than shared is the right shape for a
        // view in any case; it is just not the shape one would reach
        // for without being made to.
        let mut view = self.store.read().await?;

        // Read afresh every query rather than captured when the
        // handler was built. The TTL is what a resolver is told to
        // cache for, so a change an operator made through the API has
        // to take effect without a restart -- and a zone *removed*
        // through the API has to stop being answered for, which is the
        // `None` arm. A handler that had kept the row would go on
        // answering authoritatively for a zone the store no longer
        // holds.
        let zones = view.zones(&self.network).await?;
        let Some(zone) = zones.iter().find(|zone| zone.suffix == self.suffix) else {
            return Ok(refused());
        };

        // A name outside the suffix cannot reach here through a
        // catalog, which routes by walking labels off the query name.
        // It is answered rather than asserted because this handler can
        // also be called directly.
        if !self.origin.zone_of(name) {
            return Ok(refused());
        }

        let ttl = zone_ttl(zone);
        let at_apex = name == &self.origin;

        // The apex's SOA: the one record this zone holds that nobody
        // configured. The catalog asks for it by this exact route when
        // it needs the authority section of a denial, so this arm
        // serves both a client's own SOA query and every NXDOMAIN and
        // NODATA below.
        if at_apex && rtype == RecordType::SOA {
            let serial = serial_of(&zones, zone, view.as_mut()).await?;
            return Ok(answered(vec![self.soa(ttl, serial)]));
        }

        let held = view
            .published_name(&self.network, &name.to_string())
            .await?;

        match (held, rtype) {
            // What the zone is for. `ANY` is answered as `A` and not
            // as everything: an address record is the only type a name
            // below the apex can hold here, so the two answers are the
            // same answer, and a zone that one day holds a second type
            // revisits this arm in the same change that adds it.
            (Some(answer), RecordType::A | RecordType::ANY) => {
                Ok(answered(addresses(name, ttl, &answer)))
            }

            // The name exists and holds no record of this type.
            // NOERROR with an empty answer section -- which the
            // catalog builds out of this error -- and the zone's SOA
            // in the authority section, to say how long the absence is
            // good for. NXDOMAIN here would make a client give up on
            // every type at once, and with no AAAA anywhere in this
            // tree an AAAA query for a local name is the ordinary case
            // rather than an edge one.
            (Some(_), _) => Ok(no_data()),

            // The apex exists whatever else the zone holds, because it
            // holds the SOA. So a type the apex does not carry is the
            // same NODATA as above, and not a denial of the zone's own
            // name.
            (None, _) if at_apex => Ok(no_data()),

            // A name inside the zone that nothing holds: an
            // authoritative NXDOMAIN, decided here and never
            // forwarded. The zone is this network's own name space, so
            // there is nowhere else the answer could come from, and
            // asking anyway would tell an upstream resolver which of
            // the network's names are unused.
            (None, _) => Ok(nx_domain()),
        }
    }

    /// The zone's SOA, derived.
    ///
    /// MNAME is the apex itself rather than a host inside it, and RNAME
    /// is `hostmaster.` in front of the apex, which is the shape a
    /// declared authoritative zone on the reference implementation was
    /// observed emitting rather than this project's invention. The
    /// serial is a position in the store's own order; the four timers
    /// are the fixed values above.
    fn soa(&self, ttl: u32, serial: u32) -> Record {
        Record::from_rdata(
            self.apex.clone(),
            ttl,
            RData::SOA(SOA::new(
                self.apex.clone(),
                self.hostmaster.clone(),
                serial,
                SOA_REFRESH,
                SOA_RETRY,
                SOA_EXPIRE,
                SOA_MINIMUM,
            )),
        )
    }
}

#[async_trait::async_trait]
impl ZoneHandler for StoreZoneHandler {
    /// Primary. A teneral zone is a resource an operator created, in a
    /// network whose names this daemon is the only source of, so the
    /// daemon is authoritative for it by construction: there is no
    /// configuration in which it merely forwards with exceptions. This
    /// is what puts the `aa` bit on an answer and the zone's SOA in
    /// the authority section of a denial.
    fn zone_type(&self) -> ZoneType {
        ZoneType::Primary
    }

    /// Denied. There is no secondary, no notify and no consumer for a
    /// transfer, and a zone that could be transferred would hand one
    /// network's whole name space to whoever asked for it.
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
                // SERVFAIL rather than NXDOMAIN, because the
                // difference between "this name does not exist" and "I
                // could not find out" is the difference between a
                // client giving up and a client retrying, and only one
                // of those is true here.
                tracing::warn!(
                    network = %self.network,
                    zone = %self.suffix,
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

        // A transfer reaches here only from a caller that did not come
        // through a catalog, a catalog routing AXFR to `zone_transfer`
        // instead.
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
        // DNSSEC is absent from this tree rather than switched off, so
        // there is no proof of non-existence to return and the empty
        // answer is the complete one.
        LookupControlFlow::Continue(Ok(AuthLookup::Empty))
    }

    async fn zone_transfer(
        &self,
        _request: &Request,
        _lookup_options: LookupOptions,
        _now: u64,
    ) -> Option<(
        std::result::Result<ZoneTransfer, LookupError>,
        Option<TSigResponseContext>,
    )> {
        // REFUSED rather than NOTIMP: the server does implement the
        // question and has been configured not to answer it, which is
        // what a policy refusal is.
        Some((Err(LookupError::from(ResponseCode::Refused)), None))
    }

    fn metrics_label(&self) -> &'static str {
        "teneral-store"
    }
}

/// The records a held name answers with.
///
/// The lifetime is the origin's rather than the zone's, which is this
/// project's own policy and not anything observed. A name projected
/// from a lease can stop being true at any moment -- an operator
/// revokes the lease through the API and the address belongs to nobody
/// -- so it is published with no cacheable lifetime at all. A name an
/// operator wrote, as a record or as a binding's host name, changes
/// only when that operator changes it, so it carries the zone's TTL.
fn addresses(name: &LowerName, ttl: u32, answer: &NameAnswer) -> Vec<Record> {
    let ttl = match answer.origin {
        NameOrigin::StaticRecord | NameOrigin::Binding => ttl,
        NameOrigin::Lease => 0,
    };
    let owner = Name::from(name.clone());

    answer
        .addresses
        .iter()
        .map(|address| Record::from_rdata(owner.clone(), ttl, RData::A(A::from(*address))))
        .collect()
}

/// The SOA's serial: a position in the store's order.
///
/// The store has a total order over every change, so a zone needs no
/// serial generator, no column and no bookkeeping -- which is worth
/// more than it sounds, because nothing consumes this field. Zone
/// transfer is denied and there is no secondary and no notify, so what
/// the derivation really buys is the absence of a serial-management bug
/// in a value no resolver reads.
///
/// It is the greatest position among the zone's own row and the records
/// an operator wrote into it, and deliberately not the position of the
/// name being asked about: a serial that differed between two names in
/// one zone would not be a zone serial at all. It is deliberately not
/// the view's own position either, which moves whenever anything
/// anywhere in the store moves, including another network's lease.
///
/// Two consequences worth stating rather than discovering. A name
/// projected from a lease does not move the serial, which is sound
/// because such a name is published with no cacheable lifetime, so
/// there is nothing a serial could invalidate. And removing the most
/// recently written record in a zone lowers the serial again, because
/// the greatest position among the surviving rows is what this is --
/// harmless while nothing consumes the field, and the thing to fix
/// first if anything ever does.
async fn serial_of(zones: &[Zone], zone: &Zone, view: &mut dyn ReadHandle) -> Result<u32> {
    let mut furthest = zone.cursor.sequence();

    for record in view.static_records(&zone.network).await? {
        // The network may publish a zone inside this one, and a record
        // in the deeper zone belongs to that one rather than to this.
        // `zones` is most specific first, so the first zone a name
        // falls inside is the zone that publishes it.
        if zones
            .iter()
            .find(|candidate| inside(&record.name, &candidate.suffix))
            .is_some_and(|publisher| publisher.suffix == zone.suffix)
        {
            furthest = furthest.max(record.cursor.sequence());
        }
    }

    Ok(wrapped(furthest))
}

/// Whether the owner name `name` falls inside the zone `suffix`.
///
/// The label boundary is what is checked and not merely the suffix, so
/// `wlan` is not inside `lan`. Both arrive from the store in the same
/// canonical lower case, so there is no case folding to get wrong here.
pub(crate) fn inside(name: &str, suffix: &str) -> bool {
    name == suffix
        || name
            .strip_suffix(suffix)
            .is_some_and(|rest| rest.ends_with('.'))
}

/// A position in the store's order, as a serial on the wire.
///
/// A serial is thirty-two bits and a position is sixty-four, so a store
/// that had issued more than `u32::MAX` positions would wrap here. At a
/// million writes a day that is something over eleven thousand years,
/// and the alternative -- refusing to answer at all -- would be worse
/// than a repeated value in a field nothing reads.
fn wrapped(sequence: u64) -> u32 {
    // The remainder is below `u32::MAX` by construction, so the
    // fallback is unreachable. It is written rather than unwrapped
    // because a panic here would be a panic in every network at once.
    u32::try_from(sequence % (u64::from(u32::MAX) + 1)).unwrap_or(0)
}

/// How long a resolver may cache what this zone publishes.
pub(crate) fn zone_ttl(zone: &Zone) -> u32 {
    // The column is constrained to 0..=2147483647, so this always
    // converts. A value outside that range means something other than
    // this project has been writing the table, and "cache nothing" is
    // the safe reading of a row that cannot be trusted.
    u32::try_from(zone.ttl_seconds).unwrap_or(0)
}

/// A zone's suffix, or a label in front of it, as a name on the wire.
pub(crate) fn fqdn(name: &str) -> Result<Name> {
    format!("{name}.")
        .parse::<Name>()
        .map_err(|error| Error::Suffix {
            suffix: name.to_owned(),
            detail: error.to_string(),
        })
}

/// An answer with records in it.
pub(crate) fn answered(records: Vec<Record>) -> LookupControlFlow<AuthLookup> {
    LookupControlFlow::Continue(Ok(AuthLookup::answers(
        LookupRecords::Section(records),
        None,
    )))
}

/// The name exists and holds no record of the type asked for.
pub(crate) fn no_data() -> LookupControlFlow<AuthLookup> {
    LookupControlFlow::Continue(Err(LookupError::for_name_exists()))
}

/// The name does not exist, and this zone is the authority that says so.
pub(crate) fn nx_domain() -> LookupControlFlow<AuthLookup> {
    LookupControlFlow::Continue(Err(LookupError::from(ResponseCode::NXDomain)))
}

/// The name is not in a zone this handler answers for.
pub(crate) fn refused() -> LookupControlFlow<AuthLookup> {
    LookupControlFlow::Continue(Err(LookupError::from(ResponseCode::Refused)))
}
