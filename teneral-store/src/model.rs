//! The resources the store holds, as a caller sees them.
//!
//! Each of these carries the network it belongs to, including when it
//! was fetched through a method that already named one. Repeating it
//! costs a string and removes a class of bug: a caller that learned
//! to infer the network from the question it asked is wrong the day
//! somebody widens the question, and a layer that wants to check a
//! returned row against the network it asked for cannot do so if the
//! row does not say.
//!
//! Each also carries the cursor at which it was last written, which
//! is what makes "change this only if it is still what I read" a
//! single operation available to any caller that has read the row.
//!
//! And each carries who wrote it last. That is a rendered value and
//! not a structure, because nothing parses an actor back: it is read
//! by a person asking who moved something. It is on the row rather
//! than only in the history because the history is bounded and the
//! resource is not -- the event that named the writer is evicted on a
//! schedule, while the row it described stays until somebody changes
//! it.

use std::net::Ipv4Addr;

use crate::cursor::Cursor;
use crate::error::{Error, Result};
use crate::selector::Selector;

/// A network: the scope everything else in the store lives inside.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    /// The caller's name for it, unique in the store and opaque here.
    pub name: String,
    /// How long, in seconds, an address this network gives out is held
    /// for.
    ///
    /// The only thing a network configures beyond its name, and it is
    /// a column rather than a front-end's own setting because it is
    /// the one value an answer needs that cannot be observed. A
    /// front-end reads an interface's address and mask from the kernel
    /// for each request and remembers neither, which is observation
    /// and not state; how long a client may keep an address is a
    /// policy, and a front-end holding one would be holding
    /// per-network state of its own.
    ///
    /// Every network has one. The schema's default stands in for the
    /// networks nobody has set it on, including every network written
    /// before the column existed, because a network without a lease
    /// time is one no client can be answered from rather than one
    /// configured a little less.
    pub lease_seconds: i64,
    /// Whether this network accepts the name a client asks to be
    /// called.
    ///
    /// Off unless an operator turned it on, including for every
    /// network written before the column existed. The default is the
    /// safety argument rather than caution: the name arrives in an
    /// unauthenticated packet, so a network that accepts one has
    /// accepted a write into its own name space from whoever is on
    /// the link, and a consumer that writes the name it wants into a
    /// binding should never have that happen to it by upgrade.
    ///
    /// It governs both halves. Where it is off a lease is granted and
    /// carries no name whatever the client sent; and a name stored
    /// while it was on is not answered with while it is off, because
    /// which name a network publishes is decided when a name is read,
    /// so turning the switch off takes effect without a sweep.
    pub accept_client_names: bool,
    /// Where this network's last write sits in the store's order.
    pub cursor: Cursor,
    /// Who made the write that produced this state, as the store
    /// recorded it.
    pub written_by: String,
}

/// An interface, in a namespace, belonging to exactly one network.
///
/// The namespace and the interface name together are this resource's
/// identity across the whole store rather than within its network,
/// which is the structural half of the rule that an interface belongs
/// to one network only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    /// The network that claimed the interface.
    pub network: String,
    /// The network namespace the interface name is unique within.
    pub namespace: String,
    /// The interface's name inside that namespace.
    pub ifname: String,
    /// Where the claim sits in the store's order.
    pub cursor: Cursor,
    /// Who made the write that produced this state, as the store
    /// recorded it.
    pub written_by: String,
}

/// A contiguous span of addresses a network may allocate from.
///
/// The ends are inclusive, which is how an operator writes a pool and
/// how the protocol's own documentation of one reads. Nothing in the
/// store assumes a range is a subnet: a network may own several, or
/// none at all, and a network with none allocates nothing and only
/// ever answers from what was configured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddressRange {
    /// The network that owns the range.
    pub network: String,
    /// The range's name, unique within that network.
    pub name: String,
    /// The lowest address in the span.
    pub first: Ipv4Addr,
    /// The highest address in the span, included in it.
    pub last: Ipv4Addr,
    /// Where the range's last write sits in the store's order.
    pub cursor: Cursor,
    /// Who made the write that produced this state, as the store
    /// recorded it.
    pub written_by: String,
}

impl AddressRange {
    /// Whether `address` falls inside this range.
    ///
    /// On the type rather than at each call site because the ends are
    /// inclusive and an off-by-one here is an address handed out that
    /// no range contains, or one inside a pool that can never be
    /// allocated.
    pub fn contains(&self, address: Ipv4Addr) -> bool {
        let address = u32::from(address);

        u32::from(self.first) <= address && address <= u32::from(self.last)
    }
}

/// What an operator configured for one client identity in one
/// network.
///
/// The selector is the binding's identity within its network, and it
/// is therefore also the answer to "which selector matched" on every
/// lookup that returned this binding. That is not a coincidence to be
/// relied on quietly: the precedence between selector kinds is this
/// project's own invention, so a consumer can only check that its
/// understanding of the order matches the daemon's by being told
/// which rule was applied. Because the matched selector *is* the
/// binding's identity, a lookup cannot answer without saying.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Binding {
    /// The network the binding was configured in.
    pub network: String,
    /// The selector it is configured against, which is its identity
    /// inside that network and the selector a lookup matched on.
    pub selector: Selector,
    /// The address this client is to be answered with.
    pub address: Ipv4Addr,
    /// The name the binding contributes to its network's zones, if
    /// the operator gave it one.
    pub hostname: Option<String>,
    /// Where the binding's last write sits in the store's order.
    pub cursor: Cursor,
    /// Who made the write that produced this state, as the store
    /// recorded it.
    pub written_by: String,
}

/// A suffix one network is authoritative for, and how long the
/// records configured in it may be cached.
///
/// The suffix is the zone's identity inside its network and nothing
/// outside one: two networks publishing the same suffix is the
/// ordinary case rather than a conflict, so there is no table in
/// which a suffix exists on its own and no identifier the store could
/// hand out that would let somebody ask about a zone without naming a
/// network.
///
/// It is held in the form a lookup compares, which is lower case,
/// because a DNS name is case-insensitive and a query arrives in
/// whatever case the client sent it. Two rows differing only in case
/// would be two configurations of one zone with nothing saying which
/// a query would match.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Zone {
    /// The network that publishes it.
    pub network: String,
    /// The suffix, written without a trailing dot and in lower case,
    /// which with the network is the zone's identity.
    pub suffix: String,
    /// How long, in seconds, a resolver may cache a record this zone
    /// publishes.
    ///
    /// The only thing a zone configures beyond its suffix. Everything
    /// else an answer from it carries is derived -- the SOA's names
    /// from the suffix, its serial from the position of the most
    /// recent change affecting the zone, its timers from fixed values
    /// -- because nothing consumes a refresh or a retry here and a
    /// column nobody reads is a column that can be wrong without
    /// anybody noticing.
    ///
    /// Zero is legal and is not a sentinel for "unset": it is the
    /// honest TTL for a record that may stop being true between one
    /// query and the next.
    pub ttl_seconds: i64,
    /// Where the zone's last write sits in the store's order.
    pub cursor: Cursor,
    /// Who made the write that produced this state, as the store
    /// recorded it.
    pub written_by: String,
}

/// A kind of record a zone can publish.
///
/// One variant, and the list is short for a reason rather than by
/// accident: a type in this enum is a type an operator can configure
/// and that a query can be answered from, so a type here that nothing
/// answers would be a configured answer that is silently never given.
/// A second type arrives in the same change as the code that serves
/// it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecordType {
    /// An address record: one IPv4 address for a name.
    A,
}

impl RecordType {
    /// Every type, so that a caller can enumerate them rather than
    /// guess at the strings.
    pub const ALL: [RecordType; 1] = [RecordType::A];

    /// The type as it is stored and as a consumer sees it.
    ///
    /// Lower case rather than the DNS presentation form's `A`, for the
    /// same reason a selector kind is hyphenated lower case: the value
    /// is in a database column and in an event payload, and the
    /// rendering a person reads in a zone file is the front-end's to
    /// produce.
    pub fn as_str(self) -> &'static str {
        match self {
            RecordType::A => "a",
        }
    }

    /// The type a stored string names.
    ///
    /// A value the store wrote always parses, the column being
    /// constrained to exactly these. One that does not means
    /// something other than this code has been writing the table,
    /// which is worth saying rather than reporting as a record of
    /// some unknown type that every consumer would then have to
    /// decide what to do with.
    pub(crate) fn from_stored(value: &str) -> Result<Self> {
        RecordType::ALL
            .into_iter()
            .find(|kind| kind.as_str() == value)
            .ok_or_else(|| Error::Malformed {
                detail: format!("it holds a record of the type {value:?}"),
            })
    }
}

impl std::fmt::Display for RecordType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What a record says: its type and its data, which cannot disagree.
///
/// One value rather than a type beside a string, although the two
/// columns the store holds are exactly that. The reason is that a type
/// of `a` with data that is not an address is a row no answer can be
/// built from, and a pair of fields makes it representable -- so it
/// would have to be refused on the way in, on the way out, and
/// wherever else somebody built one. As an enum it cannot be written
/// at all, and the rendering the column holds is derived from the
/// value rather than checked against it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecordData {
    /// An address record's data: the address the name answers with.
    A(Ipv4Addr),
}

impl RecordData {
    /// Which type of record this is.
    ///
    /// An exhaustive match rather than a field, so that a variant
    /// added without a type to go with it does not compile.
    pub fn record_type(self) -> RecordType {
        match self {
            RecordData::A(_) => RecordType::A,
        }
    }

    /// The data as the store holds it and as a consumer sees it: the
    /// record's presentation form.
    ///
    /// The one place in the store where an address is rendered into
    /// text to be stored. It is sound because the rendering is
    /// canonical -- there is exactly one of them per address, so two
    /// spellings of one record cannot become two rows -- and because
    /// nothing ever asks this column the questions that make text
    /// wrong for an address: a record's data is compared for equality
    /// and never for order or containment.
    pub fn rdata(self) -> String {
        match self {
            RecordData::A(address) => address.to_string(),
        }
    }

    /// The record the two stored columns describe.
    pub(crate) fn from_row(record_type: &str, rdata: &str) -> Result<Self> {
        match RecordType::from_stored(record_type)? {
            RecordType::A => {
                let address = rdata.parse().map_err(|_| Error::Malformed {
                    detail: format!("it holds {rdata:?} as an address record's data"),
                })?;

                Ok(RecordData::A(address))
            }
        }
    }
}

/// A name an operator wrote into one of a network's zones.
///
/// The whole of this resource is its identity: the network, the name,
/// the type and the data together, with nothing left over. That is
/// deliberate and it is what the API's resource model specifies --
/// one name legitimately holds several records, so a key without the
/// data would make the second of two configured answers overwrite the
/// first. The consequence is that there is no way to change a static
/// record, because a record whose data moved is a different record,
/// and saying so as a removal and a write is what a consumer applying
/// the events has to be told in any case.
///
/// The name is the whole owner name rather than a label relative to a
/// zone -- `printer.lan` and not `printer` -- and it is held in the
/// lower-case form a lookup compares, for the reason [`Zone::suffix`]
/// is. Which zone it belongs to is not stored: it is the network's
/// zone whose suffix the name ends in, and deriving it rather than
/// recording it is what keeps a record from pointing at a zone that
/// has since been removed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StaticRecord {
    /// The network the record was configured in.
    pub network: String,
    /// The owner name, in full and in lower case.
    pub name: String,
    /// What the record says, which is the rest of its identity.
    pub data: RecordData,
    /// Where the record's last write sits in the store's order.
    pub cursor: Cursor,
    /// Who made the write that produced this state, as the store
    /// recorded it.
    pub written_by: String,
}

/// Somewhere one network sends the queries it is not authoritative
/// for.
///
/// A network with none of these does not forward, which is the whole
/// of the switch: an empty collection already says it, and a flag
/// beside it would be a second place for one fact to be wrong. A
/// resolver is per network rather than per daemon because two
/// networks legitimately want different ones -- a home network's
/// uplink resolver and a tenant network's nothing at all -- and
/// because the alternative, inheriting whatever the host resolves
/// with, would make every network a resolver for whatever the host
/// can reach, configured by nobody.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpstreamResolver {
    /// The network that forwards to it.
    pub network: String,
    /// The resolver's address, which with the network is its
    /// identity. It is reached on the protocol's own port; there is
    /// nothing here to say otherwise.
    pub address: Ipv4Addr,
    /// Where this resolver's write sits in the store's order.
    pub cursor: Cursor,
    /// Who made the write that produced this state, as the store
    /// recorded it.
    pub written_by: String,
}

/// An address a client is using in a network, as against one an
/// operator configured for it.
///
/// Keyed by `(network, address)` rather than by the client, because
/// within one network an address has at most one holder at a time
/// while a client may hold two addresses at once as it moves between
/// them. So this type names a client in a field rather than in its
/// identity, and "what does this client hold" has a list for an
/// answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lease {
    /// The network the address was leased in.
    pub network: String,
    /// The address, which with the network is the lease's identity.
    pub address: Ipv4Addr,
    /// The attribute the holder was identified by when it acquired
    /// the address.
    ///
    /// One selector rather than everything the client presented,
    /// because a holder has to be a single comparable value. It is
    /// the highest-precedence attribute the client presented at the
    /// time, by the same published order a binding lookup walks -- so
    /// a client is identified the same way whether it is being
    /// matched against configuration or given an address.
    pub holder: Selector,
    /// Where in the store's order the current holder acquired this
    /// address.
    ///
    /// This is the opaque lease id the API promises changes whenever
    /// the address changes holder, and it is a position rather than a
    /// random value: derived from the store's own order it is
    /// deterministic in a test, needs no generator, and is already
    /// something a consumer can compare against its stream. A
    /// renewal keeps it, because the holder has not changed; an
    /// acquisition issues a new one, because acquiring is what issues
    /// it.
    ///
    /// It is a cursor rather than a bare number for the reason any
    /// position here is: a sequence number from a restored backup
    /// means nothing without the epoch that says whose it is. It
    /// equals [`Lease::cursor`] for a lease that has not been renewed
    /// since it was acquired, and the two part company at the first
    /// renewal.
    pub lease_id: Cursor,
    /// When the current holder acquired the address, as seconds since
    /// the Unix epoch.
    pub acquired_at: i64,
    /// The instant the lease runs out, as seconds since the Unix
    /// epoch.
    ///
    /// Absolute rather than a duration and a start, so that expiry is
    /// a comparison against the clock rather than an arithmetic every
    /// reader repeats. This is the fact; the field below is the fact
    /// evaluated.
    pub expires_at: i64,
    /// The name the client asked to be called, if it asked and its
    /// network accepts one.
    ///
    /// One label, as the client sent it and canonicalised: the zone's
    /// suffix is appended by whatever publishes it rather than stored
    /// here, which is what stops a client placing itself in another
    /// zone. It is what the client asked for and not a statement that
    /// the network answers with it -- a name an operator's record or a
    /// binding holds, or one another client's lease got to first, is
    /// recorded here and not published. Which name a network answers
    /// with is [`ReadHandle::client_name_holder`][holder].
    ///
    /// [holder]: crate::ReadHandle::client_name_holder
    pub hostname: Option<String>,
    /// Whether the instant above had passed when this answer was
    /// produced.
    ///
    /// The store evaluates expiry rather than leaving each caller to,
    /// because the rule -- held before the instant, expired from it
    /// -- is one every caller would otherwise write again, and a
    /// caller that wrote the comparison the other way round would
    /// hand out an address somebody is using.
    ///
    /// The instant it was evaluated at is the instant the answer was
    /// produced: for a write, the one the write itself used, and for
    /// a read through a view, the one the view opened at. A view
    /// whose answers moved with the clock would not be a view --
    /// assembling a list of leases from it could report two whose
    /// states were never true together -- and a view is a thing to
    /// open, use and drop rather than to keep by. A caller holding
    /// one for longer has [`Lease::expires_at`], which is the fact
    /// rather than a reading of it.
    pub expired: bool,
    /// Where the lease's last write sits in the store's order.
    pub cursor: Cursor,
    /// Who made the write that produced this state, as the store
    /// recorded it.
    pub written_by: String,
}

/// Where a name one network answers with was written.
///
/// The three are in precedence order, highest first, and that order is
/// the whole of the rule: a name an operator wrote into a zone beats
/// everything, a binding's name beats any lease's, and between two
/// leases the one that got there first keeps it. The loser of a
/// collision gets **no name at all** rather than a mangled one -- no
/// suffix, no truncation -- because a client that silently became
/// `laptop-2` is a worse outcome than a client with no name, and
/// because inventing a name is inventing a fact about a machine.
///
/// The order is applied when a name is *read* and nowhere else, which
/// is what makes it reversible: a binding configured after a lease has
/// taken the same name takes the name back on the next query, with
/// nothing sweeping the lease and nothing restarted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NameOrigin {
    /// A record an operator wrote into one of the network's zones.
    StaticRecord,
    /// The hostname an operator gave a binding.
    Binding,
    /// The name a client asked to be called, on the lease that holds
    /// it. Only ever this where the network accepts client names.
    Lease,
}

impl NameOrigin {
    /// The origin as a consumer and a log line see it.
    pub fn as_str(self) -> &'static str {
        match self {
            NameOrigin::StaticRecord => "static-record",
            NameOrigin::Binding => "binding",
            NameOrigin::Lease => "lease",
        }
    }
}

impl std::fmt::Display for NameOrigin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What one network answers for one name, and from where.
///
/// One value for the two questions asked about a name -- what a query
/// for an owner name is answered with, and who holds a client's
/// one-label name -- because the precedence that decides both is one
/// rule and a second type for it would be a second place to get the
/// order wrong.
///
/// There is one origin and several addresses rather than a list of
/// records each with its own origin. That is the precedence saying so:
/// the highest origin that holds the name answers the whole of it, and
/// the several addresses are the case an operator configured
/// deliberately -- one name on two hosts is how a service is
/// published, and the store refuses to choose between two things
/// somebody wrote on purpose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameAnswer {
    /// The network the answer came out of.
    pub network: String,
    /// The name as it was matched, canonical and lower case: a whole
    /// owner name for a query, or the single label for a client name.
    pub name: String,
    /// Which of the three sources holds it.
    pub origin: NameOrigin,
    /// The addresses it answers with, lowest first. More than one only
    /// where an operator wrote more than one.
    pub addresses: Vec<Ipv4Addr>,
    /// Where the most recent of the writes behind this answer sits in
    /// the store's order.
    ///
    /// The position of a row and not of the read, so a caller that
    /// derives something cacheable from an answer -- a zone's serial,
    /// say -- has the position the answer last changed at.
    pub cursor: Cursor,
}

/// What the store would answer a client, and how it got there, with
/// no packet involved.
///
/// This is the diagnostic the whole project is shaped around. The
/// failure being guarded against is a silently wrong answer, observed
/// hours later inside somebody's guest; an operator or a test that
/// can ask "what *would* you say to this client on this interface"
/// converts that into a question with an immediate answer. It is
/// cheap because it is not a second implementation of anything: the
/// front-ends resolve an interface to a network and match an identity
/// against the bindings in it, and this is that same path with the
/// packet replaced by its parameters.
///
/// Every field is here because its absence is a distinct diagnosis. A
/// network of `None` means no network has claimed the interface at
/// all, which is a different fault from a network that has claimed it
/// and configured nothing. A `matched` of `None` under a network that
/// is present means the client would fall through to whatever the
/// front-end does with an unknown client. And `considered` is what
/// the lookup would have looked for, in the order it would have
/// looked: it turns "this selector matched" into "these lost, in this
/// order", which is the only complete check of an invented
/// precedence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Explanation {
    /// The namespace of the interface the client was presented as
    /// arriving on.
    pub namespace: String,
    /// The interface itself.
    pub ifname: String,
    /// The network that interface resolved to, or `None` if no
    /// network has claimed it.
    pub network: Option<String>,
    /// The binding that would answer, if any. Its selector is the one
    /// that matched.
    pub matched: Option<Binding>,
    /// The selectors the lookup would consult, highest precedence
    /// first, whether or not each had a binding.
    pub considered: Vec<Selector>,
    /// The position in the store's order this explanation was
    /// computed at, so that it can be ordered against a watch stream
    /// like any other answer.
    pub cursor: Cursor,
}

#[cfg(test)]
mod tests {
    use super::AddressRange;
    use crate::cursor::Cursor;
    use crate::identity::Epoch;
    use std::net::Ipv4Addr;

    fn range(first: &str, last: &str) -> AddressRange {
        AddressRange {
            network: "alpha".to_owned(),
            name: "pool".to_owned(),
            first: first.parse().unwrap(),
            last: last.parse().unwrap(),
            cursor: Cursor::new(Epoch::for_test("00"), 1),
            written_by: "peer:0".to_owned(),
        }
    }

    #[test]
    fn a_range_includes_both_of_its_ends() {
        let pool = range("10.0.0.10", "10.0.0.20");

        assert!(pool.contains(Ipv4Addr::new(10, 0, 0, 10)));
        assert!(pool.contains(Ipv4Addr::new(10, 0, 0, 20)));
        assert!(!pool.contains(Ipv4Addr::new(10, 0, 0, 9)));
        assert!(!pool.contains(Ipv4Addr::new(10, 0, 0, 21)));
    }

    #[test]
    fn containment_compares_addresses_and_not_their_text() {
        // The case that a dotted-quad comparison gets wrong: "10.0.0.9"
        // sorts after "10.0.0.100" as text, so a store that compared
        // the written form would place this address outside a range
        // that plainly contains it.
        let pool = range("10.0.0.9", "10.0.0.100");

        assert!(pool.contains(Ipv4Addr::new(10, 0, 0, 100)));
        assert!(pool.contains(Ipv4Addr::new(10, 0, 0, 99)));
    }
}
