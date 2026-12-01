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

use std::net::Ipv4Addr;
use std::sync::Arc;

use hickory_server::proto::op::ResponseCode;
use hickory_server::proto::rr::rdata::{A, CNAME, NS, SOA, TXT};
use hickory_server::proto::rr::{LowerName, Name, RData, Record, RecordType, TSigResponseContext};
use hickory_server::server::{Request, RequestInfo};
use hickory_server::zone_handler::{
    AuthLookup, AxfrPolicy, LookupControlFlow, LookupError, LookupOptions, LookupRecords,
    ZoneHandler, ZoneTransfer, ZoneType,
};
use teneral_store::{BindingStore, NameAnswer, NameOrigin, ReadHandle, RecordData, Zone};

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
/// in its SOA, and the one put in front of it to make the name of the
/// server that answers for the zone.
///
/// Derived rather than configured, exactly as the SOA's other names
/// are, and for the same reason: there is one host answering a teneral
/// zone -- the daemon the query reached -- so a column for its name
/// would be a column that could disagree with the only possible
/// answer.
///
/// Taken from the store rather than spelled here, because what the
/// store does with them is what makes them reserved: it leaves room
/// for them in front of every zone suffix it accepts, and it publishes
/// no projected name at either label. Two spellings of `ns` would be a
/// name this zone publishes as its own name server and the store does
/// not know to hold back.
const HOSTMASTER: &str = teneral_store::HOSTMASTER_LABEL;
const NAMESERVER: &str = teneral_store::NAMESERVER_LABEL;

/// How many aliases one answer will follow.
///
/// A number this front-end chose, and **not** one the reference
/// implementation was measured at: it has no small bound, a
/// thirteen-hop chain coming back as fourteen records in one answer
/// (`dns-cname-chased-within-held-names`). So this is a narrowing, and
/// the differential corpus records it as one.
///
/// Eight, because a chase costs a store read per hop and the reason
/// there is no cache in this front-end is that a query is a store
/// read -- so the bound is what stops one query being an unbounded
/// number of them. It is far above anything a real configuration
/// needs: the household this was built for has eleven aliases and
/// every one of them points one hop at an address record in the same
/// zone.
///
/// A chain longer than this, and a chain that loops, are answered with
/// what was gathered rather than with SERVFAIL, because a configured
/// loop is an operator's mistake and a truncated chain tells them more
/// about it than a response code does. Both are logged, which is the
/// only place an operator can find out that an answer was cut short.
const CHASE_LIMIT: usize = 8;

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
    /// `ns.` in front of the apex: the name the zone's apex NS gives,
    /// and a name inside the zone that this handler answers an address
    /// for.
    nameserver: Name,
    /// The same name as a query carries it, held rather than derived
    /// for the reason `origin` is: every query that misses inside this
    /// zone is compared against it, so building it per query would be
    /// an allocation on the busiest path there is.
    nameserver_queried: LowerName,
    /// The address `nameserver` answers with, which is the address of
    /// the interface the query arrived on.
    ///
    /// Held rather than read, because it is not store state: it is the
    /// interface the operator asked to serve, observed. The same
    /// address options 3 and 6 default to on the DHCPv4 side, and the
    /// same one a client is already talking to -- so a resolver that
    /// follows this zone's NS record arrives back here, which is the
    /// property a delegation is supposed to have.
    server: Ipv4Addr,
}

impl StoreZoneHandler {
    /// A handler answering `zone` out of `store`, served on the
    /// interface holding `server`.
    ///
    /// The zone is taken as a value read from the store rather than as
    /// a bare suffix, so a caller cannot build a handler for a zone
    /// that does not exist. Nothing is copied out of the row and kept:
    /// everything an answer carries beyond the suffix is either
    /// derived here or read again per query.
    ///
    /// `server` is the arrival interface's own address, which is not
    /// store state and cannot be: it is what the kernel says about the
    /// interface an operator asked to serve. It is what `ns.<suffix>`
    /// answers with.
    pub fn new(store: Arc<dyn BindingStore>, zone: &Zone, server: Ipv4Addr) -> Result<Self> {
        let apex = fqdn(&zone.suffix)?;
        let hostmaster = fqdn(&format!("{HOSTMASTER}.{}", zone.suffix))?;
        let nameserver = fqdn(&format!("{NAMESERVER}.{}", zone.suffix))?;
        let nameserver_queried = LowerName::new(&nameserver);

        Ok(Self {
            store,
            network: zone.network.clone(),
            suffix: zone.suffix.clone(),
            origin: LowerName::new(&apex),
            apex,
            hostmaster,
            nameserver,
            nameserver_queried,
            server,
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

        // The apex's NS: the zone's other record that nobody
        // configured. It names `ns.<suffix>`, which this handler
        // answers an address for below, and the two are derived from
        // the one suffix so neither can disagree with the other.
        //
        // The catalog asks for it by this exact route when it is
        // building the authority section of a successful SOA answer,
        // which is why an apex SOA reply now carries the NS beside it
        // -- the shape the reference implementation was measured
        // emitting (`dns-authoritative-apex-ns-follows-the-auth-server-name`)
        // and, before this, the arm that answered NODATA and left a
        // "ns_lookup errored" line in the log on every SOA query.
        //
        // Deliberately not `ANY`, exactly as the SOA above is not: a
        // client asking a zone's apex for everything is asking what
        // the zone holds, and the records that describe the zone
        // itself are answered when they are asked for by name. No
        // store read precedes this, for the same reason the SOA's arm
        // has none -- an operator cannot write an NS or an SOA, the
        // record types being the three a zone publishes, so there is
        // nothing at the apex this could be shadowing.
        if at_apex && rtype == RecordType::NS {
            return Ok(answered(vec![self.apex_ns(ttl)]));
        }

        let held = view
            .published_name(&self.network, &name.to_string())
            .await?;

        let Some(answer) = held else {
            // The apex exists whatever else the zone holds, because it
            // holds the SOA. So a type the apex does not carry is
            // NODATA and not a denial of the zone's own name.
            if at_apex {
                return Ok(no_data());
            }

            // The name this zone's apex NS gives, which nothing in the
            // store holds: answered with the address of the interface
            // the query arrived on.
            //
            // **This is a deliberate improvement on the reference
            // implementation rather than a reproduction of it.** The
            // reference publishes an apex NS naming a host inside its
            // own zone and then answers NXDOMAIN for that host
            // (`dns-authoritative-zone-does-not-answer-for-its-own-ns`),
            // so the delegation it publishes is lame by construction: a
            // resolver that followed the NS record would have nowhere
            // to go. Here the NS names the host the query already
            // reached, and saying so costs one derived record.
            //
            // This is the arm for the name nothing holds, which is the
            // precedence every other name in the zone has and the
            // right way round: a record an operator wrote at
            // `ns.<suffix>` is a record an operator wrote, and a
            // derived answer that beat it would be a configured record
            // no query is ever answered from. The apex's own NS and
            // SOA are not like that -- no operator can write either,
            // so there is nothing of theirs to lose.
            //
            // What a *projection* claims at this name is settled
            // before the read gets here: the store publishes no
            // binding's and no client's name at a label a zone derives
            // one from, so this arm is reached for a network that
            // accepts client names and has a client called `ns` on it.
            // That belongs there and not here, because a projected
            // name is answered forwards and backwards out of one
            // precedence, and a front-end that overrode it one way
            // round would be a second precedence disagreeing with the
            // first about who holds the name.
            //
            // The one case left to decide below is a record an
            // operator wrote here that says nothing about where this
            // host is.
            if name == &self.nameserver_queried {
                if matches!(rtype, RecordType::A | RecordType::ANY) {
                    return Ok(answered(vec![self.nameserver_address(ttl)]));
                }

                // The name exists -- this handler answers an address
                // for it -- so a type it does not hold is NODATA and
                // not a denial.
                return Ok(no_data());
            }

            // A name inside the zone that nothing holds: an
            // authoritative NXDOMAIN, decided here and never
            // forwarded. The zone is this network's own name space, so
            // there is nowhere else the answer could come from, and
            // asking anyway would tell an upstream resolver which of
            // the network's names are unused.
            return Ok(nx_domain());
        };

        // An alias is followed for every type but the two that are
        // asking about the node rather than about what it stands for.
        // An explicit `CNAME` query wants the alias and nothing else,
        // which is what the reference implementation was measured
        // doing ("An explicit CNAME query returns the alias alone and
        // chases nothing"); and `ANY` means every record at this node,
        // which for an alias node is the alias, RFC 1034 section 3.6.2
        // allowing nothing else there.
        if answer.alias().is_some() && !matches!(rtype, RecordType::CNAME | RecordType::ANY) {
            return Ok(answered(
                self.chase(&zones, view.as_mut(), answer, rtype).await?,
            ));
        }

        let mut records = self.records_at(&zones, &answer, rtype)?;

        // The derived address joins what the store holds at the name
        // the apex NS gives, where what it holds says nothing about
        // where that host is. A text record there is the ordinary
        // case: it takes the name, and an all-or-nothing precedence
        // would answer NODATA for the address -- the lame delegation
        // this derived record exists to avoid, brought about by a
        // record that was not about addresses at all.
        //
        // An alias is the one shape left alone. RFC 1034 section 3.6.2
        // allows nothing beside a CNAME, so an address added there
        // would publish a node no resolver should be sent; the chase
        // above has answered it already, and an alias at this name is
        // a configuration RFC 2181 section 10.3 forbids an NS record
        // to point at -- which `docs/dns.md` says, rather than this
        // code quietly correcting the operator.
        if name == &self.nameserver_queried
            && matches!(rtype, RecordType::A | RecordType::ANY)
            && answer.addresses().is_empty()
            && answer.alias().is_none()
        {
            records.push(self.nameserver_address(ttl));
        }

        if records.is_empty() {
            // The name exists and holds no record of this type.
            // NOERROR with an empty answer section -- which the
            // catalog builds out of this error -- and the zone's SOA
            // in the authority section, to say how long the absence is
            // good for. NXDOMAIN here would make a client give up on
            // every type at once, and with no AAAA anywhere in this
            // tree an AAAA query for a local name is the ordinary case
            // rather than an edge one. It is also what an address
            // query for a name holding only a text record answers,
            // which the reference implementation agrees with
            // (`dns-txt-only-name-a-query-is-nodata`).
            return Ok(no_data());
        }

        Ok(answered(records))
    }

    /// The records one held name answers a query of `rtype` with.
    ///
    /// No chase and no precedence: both are decided before this is
    /// called. What it does is turn the records the store holds for one
    /// name into records on the wire, keeping the ones the question
    /// asked about -- so an answer with nothing in it is NODATA, which
    /// is the caller's reading rather than this function's.
    ///
    /// `ANY` keeps everything, which is what RFC 1034 section 3.6.2
    /// makes it mean and a change from when an address record was the
    /// only type a name could hold: the arm that answered `ANY` as `A`
    /// said it would be revisited in the change that added a second
    /// type, and this is it.
    fn records_at(
        &self,
        zones: &[Zone],
        answer: &NameAnswer,
        rtype: RecordType,
    ) -> Result<Vec<Record>> {
        let ttl = lifetime(zones, answer);
        let owner = fqdn(&answer.name)?;

        let mut records = Vec::with_capacity(answer.records.len());
        for record in &answer.records {
            let asked_for = rtype == RecordType::ANY
                || match record {
                    RecordData::A(_) => rtype == RecordType::A,
                    RecordData::Cname(_) => rtype == RecordType::CNAME,
                    RecordData::Txt(_) => rtype == RecordType::TXT,
                };
            if !asked_for {
                continue;
            }

            records.push(on_the_wire(owner.clone(), ttl, record)?);
        }

        Ok(records)
    }

    /// An alias, and the chain it stands for as far as this network's
    /// own zones reach.
    ///
    /// The whole chain in one answer, which is what a client expects
    /// and what the reference implementation was measured doing within
    /// the names it itself holds, with `aa` set and whether or not
    /// recursion was asked for (`dns-cname-chased-within-held-names`).
    /// The alternative -- the alias alone, every time -- is correct and
    /// costs a round trip per hop.
    ///
    /// **Within this network's zones only, which is the isolation
    /// property rather than a convenience.** The probe is
    /// network-scoped, so a target in another network's zone is simply
    /// a target this network does not hold: the chase stops and the
    /// alias comes back alone, exactly as it does for a target on the
    /// public internet. Neither is forwarded and neither is denied --
    /// NOERROR with what was gathered, which is what the reference
    /// answers for a target it does not hold
    /// (`dns-cname-to-a-name-not-held-answered-alone`) and what lets a
    /// resolver ask the right server itself.
    ///
    /// Two endings are this front-end's own and are logged rather than
    /// returned in the bytes. A chain longer than [`CHASE_LIMIT`] is
    /// cut; a chain that returns to a name already in it is stopped
    /// where it closes. Both answer with the records gathered so far,
    /// because an operator reading a truncated chain learns where the
    /// mistake is and an operator reading SERVFAIL learns nothing --
    /// and the reference cannot be compared on either, a configured
    /// loop stopping it from starting at all
    /// (`dns-cname-loop-refused-at-startup`). Teneral cannot refuse a
    /// loop where it is configured: its records arrive one at a time
    /// over an API, so there is no moment at which the whole graph is
    /// in front of a validator.
    async fn chase(
        &self,
        zones: &[Zone],
        view: &mut dyn ReadHandle,
        answer: NameAnswer,
        rtype: RecordType,
    ) -> Result<Vec<Record>> {
        let mut records = Vec::new();
        let mut walked = vec![answer.name.clone()];
        let mut held = answer;

        loop {
            let Some(target) = held.alias().map(ToOwned::to_owned) else {
                // The end of the chain: a name holding data rather
                // than another alias. Whatever of it the question
                // asked about goes after the aliases, and nothing does
                // where the question was about a type this name does
                // not hold -- which is the alias chain alone, NOERROR,
                // and not NODATA, because the name the client asked
                // about does exist and does answer with something.
                records.extend(self.records_at(zones, &held, rtype)?);
                break;
            };

            records.push(on_the_wire(
                fqdn(&held.name)?,
                lifetime(zones, &held),
                &RecordData::Cname(target.clone()),
            )?);

            if walked.contains(&target) {
                tracing::warn!(
                    network = %self.network,
                    zone = %self.suffix,
                    alias = %held.name,
                    %target,
                    "a configured alias chain loops; answering with the chain up to the loop"
                );
                break;
            }

            if records.len() >= CHASE_LIMIT {
                tracing::warn!(
                    network = %self.network,
                    zone = %self.suffix,
                    alias = %held.name,
                    %target,
                    hops = CHASE_LIMIT,
                    "a configured alias chain is longer than this server will follow; \
                     answering with the first hops of it"
                );
                break;
            }

            let Some(next) = view.published_name(&self.network, &target).await? else {
                // A target none of this network's zones holds. The
                // alias stands on its own and the resolver asks again
                // for the target, which is the one place it can get
                // the right answer.
                break;
            };

            walked.push(target);
            held = next;
        }

        Ok(records)
    }

    /// The zone's apex NS, derived.
    ///
    /// One record, naming `ns.<suffix>`, at the zone's own TTL. There
    /// is no column for it and no way to configure a second: a teneral
    /// zone is answered by the one daemon the query reached, so a
    /// second name server would be a name server that does not exist.
    ///
    /// This closes a divergence `docs/dns.md` recorded rather than
    /// inventing a behaviour. A declared authoritative zone on the
    /// reference implementation emits an apex NS built from its
    /// configured server name, and a domain it merely serves locally
    /// emits none at all
    /// (`dns-authoritative-apex-ns-follows-the-auth-server-name`,
    /// `dns-local-domain-has-no-apex-ns`). A teneral zone is a
    /// declared zone and the name is derived rather than configured,
    /// so this is the same record arrived at without a configuration
    /// option.
    ///
    /// The SOA's MNAME is not changed to match it, and that is worth
    /// stating rather than leaving to be noticed. The reference builds
    /// both from one configured name, so its SOA and its NS agree;
    /// here the SOA names the apex and the NS names `ns.` in front of
    /// it. Nothing consumes MNAME -- zone transfer is refused, there
    /// is no secondary and no notify, so it is a field that has to be
    /// well formed rather than one anybody reads -- and the SOA's shape
    /// is itself a measured comparison. Aligning the two would be a
    /// change to that comparison for no consumer's benefit.
    fn apex_ns(&self, ttl: u32) -> Record {
        Record::from_rdata(
            self.apex.clone(),
            ttl,
            RData::NS(NS(self.nameserver.clone())),
        )
    }

    /// The address the name the apex NS gives answers with.
    ///
    /// One statement of it for the two places it is reached: the name
    /// nothing holds, and the name something holds that says nothing
    /// about where the host is. Two spellings of it could come to
    /// disagree about this zone's name server's address, which is the
    /// same reason the NS record and this address are both derived
    /// from the one suffix rather than configured.
    fn nameserver_address(&self, ttl: u32) -> Record {
        Record::from_rdata(self.nameserver.clone(), ttl, RData::A(A::from(self.server)))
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

/// How long a resolver may cache what one held name answers with.
///
/// The lifetime is the origin's rather than the zone's, which is this
/// project's own policy and not anything observed. A name projected
/// from a lease can stop being true at any moment -- an operator
/// revokes the lease through the API and the address belongs to nobody
/// -- so it is published with no cacheable lifetime at all. A name an
/// operator wrote, as a record or as a binding's host name, changes
/// only when that operator changes it, so it carries the zone's TTL.
///
/// Which zone's TTL is the question a chase makes real, and it is the
/// zone the *answer's own* name falls inside rather than the one the
/// query was routed to: a network publishing `lan` and `guest.lan`
/// can hold an alias in one pointing at a name in the other, and the
/// lifetime of the target's record is the target's zone's to state.
/// `zones` arrives most specific first, which is the order a name is
/// routed to a zone in, so the first match is the publisher.
///
/// A name inside none of them cannot arise -- the store refuses a
/// record outside every zone and a projection is a label inside one --
/// and if it somehow did, zero is the honest answer: cache nothing.
fn lifetime(zones: &[Zone], answer: &NameAnswer) -> u32 {
    match answer.origin {
        NameOrigin::Lease => 0,
        NameOrigin::StaticRecord | NameOrigin::Binding => zones
            .iter()
            .find(|zone| inside(&answer.name, &zone.suffix))
            .map_or(0, zone_ttl),
    }
}

/// One record the store holds, as a record on the wire.
///
/// The one place a stored record becomes rdata, so that the chase and
/// the direct answer cannot render the same record differently. It is
/// fallible for the two types that carry text: a target has to parse
/// as a name, and a text record's strings have to fit what a
/// character-string can hold. The store's write path refuses both, so
/// a failure here is a row that reached the column some other way --
/// which is why it is an error with a sentence rather than a record
/// quietly left out of the answer.
fn on_the_wire(owner: Name, ttl: u32, record: &RecordData) -> Result<Record> {
    let rdata = match record {
        RecordData::A(address) => RData::A(A::from(*address)),
        RecordData::Cname(target) => RData::CNAME(CNAME(fqdn(target)?)),
        RecordData::Txt(strings) => RData::TXT(
            TXT::try_new(strings.iter().map(|string| string.as_bytes().to_vec())).map_err(
                |error| Error::Record {
                    name: owner.to_string(),
                    detail: format!(
                        "its {} character-string(s) are not ones a text record can carry: {error}",
                        strings.len()
                    ),
                },
            )?,
        ),
    };

    Ok(Record::from_rdata(owner, ttl, rdata))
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
