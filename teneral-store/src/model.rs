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
use crate::ops::{dns_name_octets, parse_dhcp_option_value, parse_record_data};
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
/// Three variants, and the list is short for a reason rather than by
/// accident: a type in this enum is a type an operator can configure
/// and that a query can be answered from, so a type here that nothing
/// answers would be a configured answer that is silently never given.
/// A further type arrives in the same change as the code that serves
/// it, which is how these three arrived -- the constrained column, this
/// enum and the front-end's answer in one commit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecordType {
    /// An address record: one IPv4 address for a name.
    A,
    /// An alias: the canonical name this name stands for.
    Cname,
    /// A text record: one or more character-strings for a name.
    Txt,
}

impl RecordType {
    /// Every type, so that a caller can enumerate them rather than
    /// guess at the strings.
    pub const ALL: [RecordType; 3] = [RecordType::A, RecordType::Cname, RecordType::Txt];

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
            RecordType::Cname => "cname",
            RecordType::Txt => "txt",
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
///
/// Not `Copy` any more, two of the three types carrying text. The
/// alternative -- a type beside a borrowed string -- is the shape this
/// enum exists to avoid, and a clone of a record's data is a name or a
/// handful of strings.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecordData {
    /// An address record's data: the address the name answers with.
    A(Ipv4Addr),
    /// An alias's data: the canonical name the alias stands for, held
    /// in the same canonical lower case without a trailing dot that
    /// every other name in this store is held in.
    ///
    /// Deliberately not required to be a name any zone of the network
    /// publishes. A target outside them is a legal alias and is the
    /// case a chase stops at, returning the alias alone -- which is
    /// what the reference implementation was measured doing and what a
    /// resolver handles by asking again.
    Cname(String),
    /// A text record's data: its character-strings, in the order they
    /// were configured, at least one.
    ///
    /// RFC 1035 section 3.3.14 makes the rdata of one TXT record a
    /// sequence of character-strings rather than one string, and the
    /// reference implementation was measured carrying two strings in
    /// one record rather than as two records
    /// (`dns-txt-rdata-is-character-strings`). So this is a list, and
    /// the order is the operator's: nothing about a TXT record makes
    /// one order of its strings equivalent to another, so sorting them
    /// would be the store rewriting a configuration.
    Txt(Vec<String>),
}

impl RecordData {
    /// Which type of record this is.
    ///
    /// An exhaustive match rather than a field, so that a variant
    /// added without a type to go with it does not compile.
    pub fn record_type(&self) -> RecordType {
        match self {
            RecordData::A(_) => RecordType::A,
            RecordData::Cname(_) => RecordType::Cname,
            RecordData::Txt(_) => RecordType::Txt,
        }
    }

    /// The data as the store holds it and as a consumer sees it: the
    /// record's presentation form.
    ///
    /// Canonical, and that is load-bearing rather than tidy: `rdata`
    /// is a component of the table's primary key, so a record's data
    /// having two spellings would make one configured record two rows.
    /// What makes each of the three canonical is that there is exactly
    /// one rendering of each value -- one dotted quad per address, one
    /// lower-case dotless spelling per name, and one quoted form per
    /// list of strings -- and that the layer above parses what an
    /// operator wrote and writes this back rather than storing the
    /// text as typed.
    ///
    /// Nothing ever asks this column the questions that make text
    /// wrong for an address or a name: a record's data is compared for
    /// equality and never for order or containment.
    pub fn rdata(&self) -> String {
        match self {
            RecordData::A(address) => address.to_string(),
            RecordData::Cname(target) => target.clone(),
            RecordData::Txt(strings) => rendered_character_strings(strings),
        }
    }

    /// The record a type and the text an operator wrote describe, or a
    /// refusal naming the type and what about the text would not do.
    ///
    /// The one way a caller outside this crate turns the two things an
    /// operator types into a record, and so the one place the grammar
    /// of each type's data is applied. A front-end, the control API
    /// and the debugging client all come through here, which is what
    /// keeps `rdata` canonical however the record arrived -- and that
    /// is load-bearing, the column being a component of the table's
    /// primary key.
    pub fn parse(kind: RecordType, rdata: &str) -> Result<Self> {
        parse_record_data(kind, rdata).map_err(|detail| Error::Invalid {
            what: RECORD_DATA,
            detail: format!("as the data of a {kind} record, {detail}"),
        })
    }

    /// The record the two stored columns describe.
    pub(crate) fn from_row(record_type: &str, rdata: &str) -> Result<Self> {
        let kind = RecordType::from_stored(record_type)?;

        parse_record_data(kind, rdata).map_err(|detail| Error::Malformed {
            detail: format!("it holds {rdata:?} as the data of a {kind} record, and {detail}"),
        })
    }
}

/// What the store calls the thing it is refusing when a record's data
/// will not do.
const RECORD_DATA: &str = "static record data";

/// A list of character-strings as one line of presentation form: each
/// string quoted, separated by one space.
///
/// RFC 1035 section 5.1's syntax, and the canonical rendering the
/// `rdata` column holds for a TXT record. Every string is quoted even
/// where it would not have to be, and the two characters the quoted
/// form cannot carry literally are escaped with a backslash -- so there
/// is one rendering of one list and the column's equality stays sound.
/// A string holding anything else the quoted form cannot carry is
/// refused on the write path rather than escaped here, which is what
/// keeps this function total and its inverse exact.
fn rendered_character_strings(strings: &[String]) -> String {
    strings
        .iter()
        .map(|string| {
            let escaped = string.replace('\\', "\\\\").replace('"', "\\\"");
            format!("\"{escaped}\"")
        })
        .collect::<Vec<String>>()
        .join(" ")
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

/// A DHCPv4 option an operator can configure a value for.
///
/// Seven, and the list is short for the reason [`RecordType`]'s is: a
/// code here is one the front-end knows how to write into an answer,
/// so a code in this enum that nothing encodes would be a value an
/// operator configured and no client was ever given. A further code
/// arrives in the same change as the encoder that serves it.
///
/// Two of them -- [`DhcpOptionCode::Router`] and
/// [`DhcpOptionCode::DomainNameServer`] -- already have a value the
/// front-end derives from the interface a request arrived on, and a
/// configured one replaces that derivation. The derived answer is
/// right wherever the gateway and the resolver are the server itself,
/// which is the topology this daemon was first built for; it is simply
/// false on a network whose router, resolver and DHCP server are three
/// different hosts, which is the configuration these rows exist for.
///
/// What is deliberately absent is every code that describes the
/// interface or the lease -- the subnet mask, the broadcast address,
/// the lease timers, the server identifier. Those are facts the kernel
/// and the network hold, so a configured value could only contradict
/// one, and a server that let an operator state a mask disagreeing
/// with the interface's would have built a way to be silently wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DhcpOptionCode {
    /// Option 3: the routers a client should use, in order of
    /// preference (RFC 2132 section 3.5).
    Router,
    /// Option 4: the time servers, RFC 868's protocol rather than
    /// NTP's (RFC 2132 section 3.6).
    TimeServer,
    /// Option 6: the domain name servers, in order of preference
    /// (RFC 2132 section 3.8).
    DomainNameServer,
    /// Option 42: the NTP servers (RFC 2132 section 8.3).
    NtpServer,
    /// Option 44: the NetBIOS name servers (RFC 2132 section 8.5).
    NetbiosNameServer,
    /// Option 119: the domain search list (RFC 3397).
    DomainSearch,
    /// Option 121: the classless static routes (RFC 3442).
    ClasslessStaticRoute,
}

/// The shape a code's value has, which decides how it is parsed and
/// what it costs on the wire.
///
/// Derived from the code rather than stored beside it, so a value of
/// one shape cannot be written under a code of another. Three shapes
/// across seven codes, because five of the seven carry the same thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DhcpOptionShape {
    /// A list of IPv4 addresses, four octets each.
    Addresses,
    /// A list of domain names, each as RFC 1035 section 3.1 carries
    /// one.
    Names,
    /// A list of routes, each as RFC 3442 section 2 carries one.
    Routes,
}

impl DhcpOptionCode {
    /// Every code, so that a caller can enumerate them rather than
    /// guess at the numbers.
    pub const ALL: [DhcpOptionCode; 7] = [
        DhcpOptionCode::Router,
        DhcpOptionCode::TimeServer,
        DhcpOptionCode::DomainNameServer,
        DhcpOptionCode::NtpServer,
        DhcpOptionCode::NetbiosNameServer,
        DhcpOptionCode::DomainSearch,
        DhcpOptionCode::ClasslessStaticRoute,
    ];

    /// The number the protocol gives it, which is what the column
    /// holds and what an operator writes.
    pub fn number(self) -> u8 {
        match self {
            DhcpOptionCode::Router => 3,
            DhcpOptionCode::TimeServer => 4,
            DhcpOptionCode::DomainNameServer => 6,
            DhcpOptionCode::NtpServer => 42,
            DhcpOptionCode::NetbiosNameServer => 44,
            DhcpOptionCode::DomainSearch => 119,
            DhcpOptionCode::ClasslessStaticRoute => 121,
        }
    }

    /// What a person calls it.
    ///
    /// Hyphenated lower case, like a selector kind and a record type,
    /// and for the same reason: the value appears in a refusal an
    /// operator reads and in a subcommand they type, and neither is a
    /// place to read a Rust identifier. It is not what the column
    /// holds -- that is the number above -- so a refusal can afford to
    /// say both, which is what it does.
    pub fn as_str(self) -> &'static str {
        match self {
            DhcpOptionCode::Router => "router",
            DhcpOptionCode::TimeServer => "time-server",
            DhcpOptionCode::DomainNameServer => "domain-name-server",
            DhcpOptionCode::NtpServer => "ntp-server",
            DhcpOptionCode::NetbiosNameServer => "netbios-name-server",
            DhcpOptionCode::DomainSearch => "domain-search",
            DhcpOptionCode::ClasslessStaticRoute => "classless-static-route",
        }
    }

    /// The code a number names, or `None` for one this build does not
    /// serve.
    ///
    /// `None` rather than a refusal, because the callers differ in
    /// what they want said: a request naming an unknown code is
    /// refused with a sentence, and a row holding one is a malformed
    /// database. Both are built from this.
    pub fn from_number(value: u8) -> Option<Self> {
        DhcpOptionCode::ALL
            .into_iter()
            .find(|code| code.number() == value)
    }

    /// The code a stored number names.
    ///
    /// A value the store wrote always parses, the column being
    /// constrained to exactly these seven. One that does not means
    /// something other than this code has been writing the table,
    /// which is worth saying rather than reporting as an option of
    /// some unknown code that the front-end would then have to decide
    /// what to do with.
    pub(crate) fn from_stored(value: i64) -> Result<Self> {
        u8::try_from(value)
            .ok()
            .and_then(DhcpOptionCode::from_number)
            .ok_or_else(|| Error::Malformed {
                detail: format!("it holds a configured value for the DHCP option {value}"),
            })
    }

    /// The shape this code's value has.
    pub(crate) fn shape(self) -> DhcpOptionShape {
        match self {
            DhcpOptionCode::Router
            | DhcpOptionCode::TimeServer
            | DhcpOptionCode::DomainNameServer
            | DhcpOptionCode::NtpServer
            | DhcpOptionCode::NetbiosNameServer => DhcpOptionShape::Addresses,
            DhcpOptionCode::DomainSearch => DhcpOptionShape::Names,
            DhcpOptionCode::ClasslessStaticRoute => DhcpOptionShape::Routes,
        }
    }
}

impl std::fmt::Display for DhcpOptionCode {
    /// The number and the name together, which is what a refusal and a
    /// log line want: the number is what the operator wrote and the
    /// name is what it means.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.number(), self.as_str())
    }
}

/// One route of a classless static route option.
///
/// RFC 3442 section 2: a destination described by a prefix length and
/// only the significant octets of the prefix, then the router to send
/// that destination's traffic to. A prefix length of zero contributes
/// no destination octets at all, which is how the default route is
/// expressed and the case most likely to be got wrong.
///
/// The store only ever produces one of these from a value it has
/// already refused the alternatives to, so a route read back from a
/// row has a prefix length of at most 32 and no host bits set in its
/// destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ClasslessRoute {
    /// How many leading bits of the destination are significant, 0 to
    /// 32.
    pub prefix_length: u8,
    /// The destination network, with no bits set below the prefix.
    pub destination: Ipv4Addr,
    /// The router that destination's traffic goes to.
    pub router: Ipv4Addr,
}

impl ClasslessRoute {
    /// How many octets of the destination travel on the wire.
    ///
    /// RFC 3442 section 2: the significant octets only, rounded up, so
    /// a /0 sends none and a /25 sends four.
    pub fn destination_octets(self) -> usize {
        usize::from(self.prefix_length).div_ceil(8)
    }
}

/// What a configured option says, parsed into what its code means.
///
/// One value rather than the text the column holds, for the reason
/// [`RecordData`] is an enum rather than a type beside a string: a
/// front-end building an answer needs the addresses or the routes
/// themselves, and a second parser over the stored text would be a
/// second statement of a grammar that is already written once, on the
/// write path. The text is derived from this by [`DhcpOptionValue::rendered`]
/// rather than checked against it.
///
/// Which shape goes with which code is [`DhcpOptionCode::shape`]'s
/// answer and not a question asked here. The store is the only thing
/// that builds one of these, and it builds it from the code, so a
/// value whose shape does not match its code cannot be stored or read
/// back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DhcpOptionValue {
    /// The addresses a list-of-addresses code carries, in the order
    /// they were configured.
    ///
    /// The order is preserved and never sorted: RFC 2132 says these
    /// lists are in order of preference, so sorting them would be the
    /// store quietly reordering an operator's first choice of
    /// resolver.
    Addresses(Vec<Ipv4Addr>),
    /// The names a domain search list carries, each canonical.
    Names(Vec<String>),
    /// The routes a classless static route option carries, in the
    /// order they were configured.
    Routes(Vec<ClasslessRoute>),
}

impl DhcpOptionValue {
    /// The value as the store holds it and as a consumer sees it.
    ///
    /// Canonical, which is what makes the column's equality sound and
    /// what stops one configuration having two spellings: the parts
    /// are rendered one way each and joined one way, so a value that
    /// went in with spaces in it comes back without them. The
    /// separators are the two an operator types -- a comma between the
    /// parts of a list, and a semicolon between the routes of a route
    /// list, whose own parts are already comma-separated.
    pub fn rendered(&self) -> String {
        match self {
            DhcpOptionValue::Addresses(addresses) => addresses
                .iter()
                .map(Ipv4Addr::to_string)
                .collect::<Vec<String>>()
                .join(","),
            DhcpOptionValue::Names(names) => names.join(","),
            DhcpOptionValue::Routes(routes) => routes
                .iter()
                .map(|route| {
                    format!(
                        "{},{},{}",
                        route.prefix_length, route.destination, route.router
                    )
                })
                .collect::<Vec<String>>()
                .join(";"),
        }
    }

    /// How many octets this value occupies as an option's value,
    /// written out in full.
    ///
    /// This is the number the 255-octet refusal is made against, and
    /// it is an **upper bound** on what an encoder will write rather
    /// than a prediction of it. It matters for one shape: RFC 3397
    /// section 2 permits the names of a search list to share a suffix
    /// by pointing at one already written, which only ever makes the
    /// value shorter, and the reference implementation was measured
    /// doing exactly that. So a bound computed without compression can
    /// refuse a value a compressing encoder would have fitted, and can
    /// never accept one it could not write -- and that asymmetry is
    /// the reason for computing it this way round, because the
    /// function that writes an answer's bytes is infallible and has
    /// nowhere to report a value that did not fit.
    ///
    /// The cost of the conservative direction is nothing a real
    /// configuration meets: a household's two search domains cost
    /// about thirty octets of the two hundred and fifty-five, and the
    /// compression the bound ignores would have saved eleven of them.
    pub fn encoded_len(&self) -> usize {
        match self {
            // Four octets each, and the length is a multiple of four:
            // RFC 2132 sections 3.5, 3.6, 3.8, 8.3 and 8.5 all say the
            // same thing in the same words.
            DhcpOptionValue::Addresses(addresses) => addresses.len() * 4,
            // Each name as RFC 1035 section 3.1 carries one: a length
            // octet per label, the label, and the root's zero.
            DhcpOptionValue::Names(names) => names.iter().map(|name| dns_name_octets(name)).sum(),
            // RFC 3442 section 2: the prefix length, the significant
            // octets of the destination, and four octets of router.
            DhcpOptionValue::Routes(routes) => routes
                .iter()
                .map(|route| 1 + route.destination_octets() + 4)
                .sum(),
        }
    }

    /// The value the two stored columns describe.
    pub(crate) fn from_row(code: DhcpOptionCode, value: &str) -> Result<Self> {
        parse_dhcp_option_value(code, value).map_err(|detail| Error::Malformed {
            detail: format!(
                "it holds {value:?} as the value of the DHCP option {code}, and {detail}"
            ),
        })
    }
}

/// A value an operator configured for one DHCPv4 option in one
/// network.
///
/// Keyed `(network, code)`, with the value the only part that can
/// change: one network answers one value for one code, so an operator
/// moving a network's resolver is changing this row rather than
/// removing one and writing another -- which would also leave a window
/// in which the network advertised no resolver at all.
///
/// The same code in another network is a different option value and the
/// ordinary case rather than a conflict. A row for a code the
/// front-end derives replaces the derivation; a code with no row keeps
/// whatever the front-end derives, which for every code but two is
/// nothing at all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DhcpOption {
    /// The network that answers with it.
    pub network: String,
    /// The code, which with the network is the option value's
    /// identity.
    pub code: DhcpOptionCode,
    /// What the network answers for that code.
    pub value: DhcpOptionValue,
    /// Where this value's last write sits in the store's order.
    pub cursor: Cursor,
    /// Who made the write that produced this state, as the store
    /// recorded it.
    pub written_by: String,
}

/// A name inside one of a network's own zones that is sent to a
/// resolver instead of being answered.
///
/// The exception a zone's authority is carved by. Every other name
/// inside a zone is this daemon's to answer, and a miss is an
/// authoritative denial that is never forwarded -- which is the right
/// default and the exact opposite of what one name needs: a challenge
/// record written into the public DNS by whoever issues a certificate
/// lives *inside* a suffix the network is otherwise authoritative for,
/// and a renewal that cannot see its own challenge is a renewal that
/// fails.
///
/// It is not an [`UpstreamResolver`] with a name on it. A resolver is
/// where a network sends what it is not authoritative for; this beats
/// the authority. The whole of the resource is its identity -- the
/// network, the name and the address -- so there is nothing about one
/// to change, and several rows for one name are several resolvers for
/// that name.
///
/// A row covers its name and every name beneath it at label
/// boundaries, with the longest matching row winning and no row
/// leaving the zone's own answer exactly as it was. That matching is
/// the front-end's and not this type's, and one consequence of it is
/// worth carrying here because it is the thing a reader assumes
/// otherwise: `_acme-challenge.host.example` is not beneath
/// `_acme-challenge.example`, being the same first label under a
/// different parent, so a per-host challenge name needs a row of its
/// own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ForwardName {
    /// The network the exception was configured in.
    pub network: String,
    /// The owner name, in full and in lower case, covering itself and
    /// everything beneath it.
    pub name: String,
    /// The resolver that name is sent to, which with the name is the
    /// rest of the identity. It is reached on the protocol's own port;
    /// there is nothing here to say otherwise.
    pub address: Ipv4Addr,
    /// Where this row's write sits in the store's order.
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
/// There is one origin and several records rather than a list of
/// records each with its own origin. That is the precedence saying so:
/// the highest origin that holds the name answers the whole of it, and
/// the several records are the case an operator configured
/// deliberately -- one name on two hosts is how a service is
/// published, and the store refuses to choose between two things
/// somebody wrote on purpose.
///
/// The records and not the addresses, since a zone holds more than
/// addresses. A name a binding or a lease projects is one address
/// record and nothing else, because that is the whole of what a
/// projection can say; a name an operator wrote may be addresses, or
/// one alias, or text. [`NameAnswer::addresses`] is the address view of
/// it, for the two callers -- the DHCPv4 front-end and the reverse
/// probe -- whose question really is about addresses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NameAnswer {
    /// The network the answer came out of.
    pub network: String,
    /// The name as it was matched, canonical and lower case: a whole
    /// owner name for a query, or the single label for a client name.
    pub name: String,
    /// Which of the three sources holds it.
    pub origin: NameOrigin,
    /// The records it answers with, in the store's own order: by type
    /// and then by data, which is the order the table's key holds them
    /// in. More than one only where an operator wrote more than one.
    ///
    /// Never empty. A name nothing holds is `None` rather than an
    /// answer with nothing in it, which is what keeps "held" and
    /// "answers something" the same question.
    pub records: Vec<RecordData>,
    /// Where the most recent of the writes behind this answer sits in
    /// the store's order.
    ///
    /// The position of a row and not of the read, so a caller that
    /// derives something cacheable from an answer -- a zone's serial,
    /// say -- has the position the answer last changed at.
    pub cursor: Cursor,
}

impl NameAnswer {
    /// The addresses this name answers with, lowest first.
    ///
    /// The address view of [`NameAnswer::records`], and empty where the
    /// name is held by something other than an address record -- an
    /// alias or a text record, which hold no address and whose
    /// presence is still what makes the name held. A caller asking
    /// this is asking about addresses; a caller that needs to know
    /// whether the name is held at all has the `Option` around the
    /// answer.
    pub fn addresses(&self) -> Vec<Ipv4Addr> {
        let mut addresses: Vec<Ipv4Addr> = self
            .records
            .iter()
            .filter_map(|record| match record {
                RecordData::A(address) => Some(*address),
                RecordData::Cname(_) | RecordData::Txt(_) => None,
            })
            .collect();
        addresses.sort_unstable();

        addresses
    }

    /// The one alias this name is held by, if it is held by one.
    ///
    /// At most one, which the write path enforces rather than this
    /// reading hoping for: RFC 1034 section 3.6.2 allows no other data
    /// at a name an alias is held at, and a second alias is other data
    /// as far as the first is concerned.
    pub fn alias(&self) -> Option<&str> {
        self.records.iter().find_map(|record| match record {
            RecordData::Cname(target) => Some(target.as_str()),
            RecordData::A(_) | RecordData::Txt(_) => None,
        })
    }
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
