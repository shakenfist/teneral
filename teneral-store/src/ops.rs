//! Every statement the store runs, and the events each write emits.
//!
//! All of the SQL in this crate is here, in `lease.rs`, in
//! `history.rs`, in `tokens.rs`, or in a migration, which is
//! deliberate: it is the
//! part a reviewer reads most closely, and the rule that every
//! operation is scoped to a network is only checkable if the
//! statements can be read together. Nothing in this module is public,
//! and no type from `rusqlite` appears in any signature that leaves
//! the crate.
//!
//! The lease statements are in a module of their own because a lease
//! is a state machine rather than a set of statements over a row, and
//! because the order it chooses an address in is the one rule in this
//! store that is cited to a published specification. Keeping that
//! order beside its citation is worth more than keeping every
//! statement in one file. The history's are in one of their own
//! because they are the reads a consumer resumes from, and what holds
//! them together is a contract about gaps and overlaps rather than a
//! table. All three modules state the network-scoping rule and all
//! three pass every row they return through the same check.
//!
//! The functions come in two shapes. A read takes a connection and
//! answers from whatever view that connection has -- which, for a
//! connection inside a read transaction, is a fixed position in the
//! store's history. A write takes the connection mutably, runs one
//! transaction, and returns the cursor it was assigned.
//!
//! **A write appends its event inside its own transaction, before the
//! row it describes.** Both halves of that matter. In the same
//! transaction, because a store whose history can be missing a change
//! that happened is worse than one that refused the change: a
//! consumer watching the history would carry on believing a state the
//! store has left. Before the row, because the event's sequence
//! number *is* the cursor the write is assigned, and the row records
//! that cursor -- so the number has to exist before the row can hold
//! it. The event is the write's result rather than its intention: a
//! constraint that refuses the row rolls the event back with it, so
//! there is no event for a write that did not happen.
//!
//! Appending is also where the history's bound is applied, in the same
//! transaction again, which is why every append below goes through
//! [`crate::history::appended`] rather than reading the engine's own
//! last row id. See there for why the two are one operation.
//!
//! **A write stamps the actor that made it in the same statement as
//! the row and the event.** Not a second statement afterwards: a
//! write whose attribution can fail separately is a write whose
//! attribution is sometimes absent, and a row that says who wrote it
//! only most of the time is a row nobody can read the answer off. It
//! goes into both the event and the row, because the history is
//! evicted on a bound and the question outlives it.

use std::net::Ipv4Addr;

use rusqlite::{Connection, OptionalExtension, Transaction, params};

use crate::actor::Actor;
use crate::clock::Clock;
use crate::cursor::Cursor;
use crate::error::{Error, Result};
use crate::guard::CrossNetworkGuard;
use crate::history::{self, EventKind, Retention};
use crate::identity::Epoch;
use crate::lease;
use crate::model::{
    AddressRange, Attachment, Binding, ClasslessRoute, DhcpOption, DhcpOptionCode, DhcpOptionShape,
    DhcpOptionValue, Explanation, ForwardName, NameAnswer, NameOrigin, Network, RecordData,
    RecordType, StaticRecord, UpstreamResolver, Zone,
};
use crate::selector::{ClientIdentity, Selector};

/// What the store calls a network when it has to say so to a person.
pub(crate) const NETWORK: &str = "network";
/// What it calls an attachment.
pub(crate) const ATTACHMENT: &str = "attachment";
/// What it calls an address range.
pub(crate) const RANGE: &str = "address range";
/// What it calls a binding.
pub(crate) const BINDING: &str = "binding";
/// What it calls a lease.
pub(crate) const LEASE: &str = "lease";
/// What it calls a zone.
pub(crate) const ZONE: &str = "zone";
/// What it calls a record an operator wrote into a zone.
pub(crate) const STATIC_RECORD: &str = "static record";
/// What it calls somewhere a network forwards to.
pub(crate) const UPSTREAM_RESOLVER: &str = "upstream resolver";
/// What it calls a value an operator configured for a DHCP option.
pub(crate) const DHCP_OPTION: &str = "DHCP option";
/// What it calls a name a network sends to a resolver of its own
/// instead of answering.
pub(crate) const FORWARD_NAME: &str = "forwarded name";

/// The identity an event reports a binding by: its selector, which is
/// the whole of what makes it unique inside its network.
///
/// The kind and the value are joined with a colon, and that is
/// unambiguous even though a value may itself contain colons -- a
/// hardware address does. The kind side cannot: the column it comes
/// from is constrained to five hyphenated words, so the first colon in
/// this string is always the separator and everything after it is the
/// value. The attachment identity above needs a refusal instead of
/// this reasoning because both of *its* halves are operator-supplied
/// names.
pub(crate) fn binding_id(selector: &Selector) -> String {
    format!("{}:{}", selector.kind().as_str(), selector.value())
}

/// The longest a name may be.
///
/// Not a limit the database needs -- SQLite would take a megabyte of
/// it quite happily -- but one every log, error message and event
/// that repeats the name does. The value is generous enough that no
/// legitimate name meets it: a network namespace name is a filename,
/// an interface name is fifteen characters, and a network's name is
/// at most a UUID unless somebody is being inventive.
const NAME_LIMIT: usize = 255;

/// Refuse a name the store would not be able to report back.
///
/// Three rules, each with a reason. Empty, because every message that
/// names the resource would then name nothing. Over the length limit,
/// for the reason above. Containing a control character, because the
/// name travels through logs and event payloads and a newline in the
/// middle of one is how a single event becomes two plausible-looking
/// ones.
pub(crate) fn validate_name(what: &'static str, value: &str) -> Result<()> {
    if value.is_empty() {
        return Err(Error::Invalid {
            what,
            detail: "it is empty".to_owned(),
        });
    }

    if value.len() > NAME_LIMIT {
        return Err(Error::Invalid {
            what,
            detail: format!(
                "it is {} bytes long, and the limit is {NAME_LIMIT}",
                value.len()
            ),
        });
    }

    if let Some(offending) = value.chars().find(|c| c.is_control()) {
        return Err(Error::Invalid {
            what,
            detail: format!("it contains the control character {:?}", offending),
        });
    }

    Ok(())
}

/// The separator that joins a namespace and an interface name into
/// the identity an event reports.
const ATTACHMENT_SEPARATOR: char = '/';

/// Refuse a namespace or interface name that cannot be rendered into
/// an attachment's identity unambiguously.
///
/// An attachment's identity is two names, and an event carries it as
/// one string. Joining them with a separator either of them could
/// contain would make `a/b` + `c` and `a` + `b/c` the same event, so
/// the separator is refused in the parts instead of being escaped --
/// neither a network namespace, which is a filename, nor an interface
/// name can legitimately contain one.
fn validate_name_part(what: &'static str, value: &str) -> Result<()> {
    validate_name(what, value)?;

    if value.contains(ATTACHMENT_SEPARATOR) {
        return Err(Error::Invalid {
            what,
            detail: format!(
                "it contains {ATTACHMENT_SEPARATOR:?}, which separates the two halves of an interface's identity"
            ),
        });
    }

    Ok(())
}

/// An attachment's identity, as an event reports it.
pub(crate) fn attachment_id(namespace: &str, ifname: &str) -> String {
    format!("{namespace}{ATTACHMENT_SEPARATOR}{ifname}")
}

/// The separator that joins the three parts of a static record's
/// identity into the one string an event carries.
const RECORD_SEPARATOR: char = '/';

/// A static record's identity, as an event and an error report it:
/// its name, its type and its data, the network being named
/// separately by both.
///
/// The first two parts cannot contain the separator and that is what
/// makes this injective: a name has been through
/// [`canonical_record_name`], so it holds only letters, digits,
/// hyphens, underscores and dots, and a type comes from a column
/// constrained to one word. The data, which is the last part, may
/// contain it -- a text record's character-strings are an operator's
/// own text and a slash in one is ordinary -- and that costs nothing,
/// because everything after the second separator is the data. The
/// attachment identity above has to refuse its separator instead,
/// because both of its halves are operator-supplied names with no
/// grammar of their own.
pub(crate) fn static_record_id(name: &str, data: &RecordData) -> String {
    format!(
        "{name}{RECORD_SEPARATOR}{}{RECORD_SEPARATOR}{}",
        data.record_type().as_str(),
        data.rdata()
    )
}

/// An upstream resolver's identity as an event and an error report
/// it: its address, the network being named separately by both.
pub(crate) fn resolver_id(address: Ipv4Addr) -> String {
    address.to_string()
}

/// A configured option value's identity as an event and an error
/// report it: the code's number, the network being named separately
/// by both.
///
/// The number rather than the name, because the number is what the
/// column holds and what an operator writes in every configuration
/// grammar this replaces. The name is in the message beside it, which
/// is what [`DhcpOptionCode`]'s `Display` is for; an identity is one
/// value and not a sentence.
pub(crate) fn dhcp_option_id(code: DhcpOptionCode) -> String {
    code.number().to_string()
}

/// A forwarded name's identity as an event and an error report it:
/// the name and the resolver it goes to, the network being named
/// separately by both.
///
/// Both halves, because both are in the key: one name sent to two
/// resolvers is two rows, and an identity naming only the name would
/// make a consumer applying the second of them overwrite the first.
/// The separator is the one a static record's identity uses, and it
/// is safe here for the same reason -- a canonical DNS name cannot
/// hold it, and an address cannot either.
pub(crate) fn forward_name_id(name: &str, address: Ipv4Addr) -> String {
    format!("{name}{RECORD_SEPARATOR}{address}")
}

/// The longest a DNS name may be, in the octets it occupies on the
/// wire.
///
/// RFC 1035 section 2.3.4. A name is carried as a sequence of labels,
/// each preceded by its own length octet and terminated by the root's
/// zero, so the cost of a name is the sum of its labels' lengths plus
/// one octet apiece plus one for the root -- which is what the
/// arithmetic below counts, rather than the length of the text an
/// operator typed.
const DNS_NAME_LIMIT: usize = 255;

/// The longest a single label may be, in octets.
///
/// RFC 1035 section 2.3.4 again. The two high bits of a label's
/// length octet are reserved for the compression pointer, so a length
/// has six bits and a longer label has nowhere to say how long it is.
const DNS_LABEL_LIMIT: usize = 63;

/// The label a zone's handler puts in front of the suffix to make the
/// mail box its SOA names.
pub const HOSTMASTER_LABEL: &str = "hostmaster";

/// The label a zone's handler puts in front of the suffix to make the
/// name of the server that answers for it.
///
/// `ns` is the conventional label, and the one the reference
/// implementation was given when its apex NS was measured.
pub const NAMESERVER_LABEL: &str = "ns";

/// The labels a zone derives a name from, inside every zone a network
/// publishes.
///
/// Spelled in this crate rather than in the front-end that builds the
/// names out of them, because what makes them reserved is what this
/// store does about them: it leaves room for the longest in front of
/// every suffix it accepts ([`DERIVED_NAME_OCTETS`]), and it publishes
/// no projected name at any of them ([`client_name_holder`]). Both of
/// those are derived from this one list, so a third derived name is
/// added here and the room and the reservation follow it.
pub const DERIVED_LABELS: [&str; 2] = [HOSTMASTER_LABEL, NAMESERVER_LABEL];

/// Whether `label` is one a zone derives a name from.
///
/// Case-insensitively, because the callers are not all holding a
/// canonical name: the DHCPv4 front-end asks with the label as the
/// client sent it, so that it can tell an operator why a client was
/// not given the name it asked for.
pub fn is_derived_label(label: &str) -> bool {
    DERIVED_LABELS
        .iter()
        .any(|derived| derived.eq_ignore_ascii_case(label))
}

/// How many octets the longest name a zone's own handler derives puts
/// in front of that zone's suffix.
///
/// `hostmaster` is that name -- the mail box the SOA names -- at one
/// length octet and ten for the label. The apex NS's `ns` is shorter
/// and the apex itself adds nothing, so this one number is the whole
/// of the room those names need.
///
/// Computed from [`DERIVED_LABELS`] rather than written down, so that
/// a derived name added to that list widens the room a suffix has to
/// leave without anybody doing the arithmetic again. The store's
/// `a_zone_suffix_with_no_room_for_the_names_it_derives_is_refused`
/// holds the arithmetic itself to eleven, which is what would notice a
/// change to this expression.
///
/// It is subtracted from [`DNS_NAME_LIMIT`] on the zone's write path
/// because the alternative is a zone the API took and the DNS
/// front-end cannot serve: a suffix inside the limit on its own and
/// outside it once prefixed makes the name the front-end builds
/// unbuildable, and that failure lands when a catalog is next built
/// rather than when the write happened -- a daemon that will not
/// start for an interface, for a write that was accepted. Refusing
/// where the operator is standing is the rule this store keeps
/// everywhere else.
///
/// Stated here and held to it there. The front-end's
/// `the_names_a_zone_derives_fit_the_room_the_store_leaves` asserts
/// every prefix it puts in front of a suffix is within this, so a
/// derived name longer than `hostmaster` fails that test rather than
/// making this number quietly not enough.
pub const DERIVED_NAME_OCTETS: usize = longest_derived_label() + 1;

/// The longest of [`DERIVED_LABELS`], in characters.
///
/// A `const fn` and a loop rather than an iterator, which is what a
/// constant can be computed with: the length has to be a constant, or
/// the write path's refusal would be reading it at run time to answer
/// a question about a schema.
const fn longest_derived_label() -> usize {
    let mut longest = 0;
    let mut index = 0;

    while index < DERIVED_LABELS.len() {
        let length = DERIVED_LABELS[index].len();
        if length > longest {
            longest = length;
        }
        index += 1;
    }

    longest
}

/// The canonical form of a DNS name, or a sentence saying what is
/// wrong with it, with the rule about a label's characters supplied by
/// the caller.
///
/// This is where the wire format's own rules are written, once:
/// everything refused here for a length -- an empty label, a label
/// over sixty-three octets, a name that would not fit in two hundred
/// and fifty-five -- is a name the wire format cannot carry at all, so
/// there is no caller for which a different answer would be right.
///
/// **Which characters a label may hold is the one rule that is not
/// the wire format's, and it is therefore not decided here.** The wire
/// carries arbitrary octets in a label (RFC 1035 section 2.3.4), and
/// RFC 2181 section 11 says plainly that the letter-digit-hyphen rule
/// is a restriction on *host names* rather than on names. So a name an
/// operator writes as a record's owner or as an alias's target may
/// hold an underscore, and a name that will be published as a host's
/// own -- a binding's, a lease's, or the one a client asks for in
/// option 12 -- may not. Both go through the arithmetic below and
/// differ in the one rule that differs, which is passed in rather than
/// branched on: a caller names [`canonical_record_name`] or
/// [`canonical_host_name`] and gets that rule, where a single function
/// with a mode would be one place for the wrong caller to be given the
/// wrong one.
///
/// An earlier version of this comment predicted this change. It said
/// the narrow rule was right "because the only record type this store
/// holds is a host's address", and that "the day a record type that
/// needs an underscore arrives, the rule relaxes in the same change as
/// the type". The alias and the text record arrived in that change,
/// and `_acme-challenge` is a text record's owner name on the network
/// that asked for them, so the prediction is spent and the split above
/// is what it became.
///
/// Three things it does rather than refuses. A trailing dot is
/// removed, because a name with one and a name without are the same
/// name and the store holds one row for one name. The name is lowered,
/// because a DNS name is case-insensitive (RFC 4343) while a TEXT
/// column is not, so without this `LAN` and `lan` would be two
/// configurations of one zone with nothing saying which a query would
/// match. And an internationalised name is refused rather than
/// encoded: the wire carries the encoded form, so that is what an
/// operator configures, and a store that encoded on the way in would
/// hand back something nobody wrote.
fn canonicalise_dns_name(
    value: &str,
    label_characters: fn(&str) -> std::result::Result<(), String>,
) -> std::result::Result<String, String> {
    if value.is_empty() {
        return Err("it is empty".to_owned());
    }

    // The root's own trailing dot, removed before the labels are
    // split so that `lan.` does not read as a name with an empty
    // label on the end. A second one is a name with an empty label
    // and is refused below, which is what `lan..` is.
    let trimmed = value.strip_suffix('.').unwrap_or(value);

    if trimmed.is_empty() {
        return Err("it is the root, which is not a name this store can publish".to_owned());
    }

    for label in trimmed.split('.') {
        if label.is_empty() {
            return Err(format!(
                "{value:?} has an empty label, so it is two names with nothing between them"
            ));
        }

        if label.len() > DNS_LABEL_LIMIT {
            return Err(format!(
                "its label {label:?} is {} octets long, and a label cannot exceed \
                 {DNS_LABEL_LIMIT}",
                label.len()
            ));
        }

        label_characters(label)?;

        if label.starts_with('-') || label.ends_with('-') {
            return Err(format!("its label {label:?} begins or ends with a hyphen"));
        }
    }

    let wire = dns_name_octets(trimmed);
    if wire > DNS_NAME_LIMIT {
        return Err(format!(
            "it occupies {wire} octets on the wire, and a name cannot exceed {DNS_NAME_LIMIT}"
        ));
    }

    Ok(trimmed.to_ascii_lowercase())
}

/// What one label of a host's own name may hold.
///
/// RFC 1035 section 2.3.1's preferred syntax with RFC 1123 section
/// 2.1's relaxation that a label may begin with a digit: letters,
/// digits and hyphens. This is the rule for a name that will be
/// published as a host's -- which is what RFC 1123 restricts -- and
/// not for a name in general.
fn host_name_label(label: &str) -> std::result::Result<(), String> {
    if let Some(offending) = label
        .chars()
        .find(|c| !c.is_ascii_alphanumeric() && *c != '-')
    {
        return Err(format!(
            "its label {label:?} contains {offending:?}, and a host's name is letters, digits \
             and hyphens"
        ));
    }

    Ok(())
}

/// What one label of a record's owner name or an alias's target may
/// hold.
///
/// The host name's characters and the underscore, in any label rather
/// than only the first. RFC 2181 section 11 is the authority for a
/// name being allowed to hold a label the host name syntax would not,
/// and the reference implementation agrees: an underscore was measured
/// accepted in any label of a configured name, for every record type,
/// and answered unrewritten
/// (`dns-underscore-accepted-in-a-configured-record-name`).
///
/// The underscore and not arbitrary octets, which is a narrowing with
/// a reason. A label the wire can carry and this refuses is a name an
/// operator could configure here and could not type into any tool that
/// would query it; the underscore is the one such character a real
/// configuration uses, `_acme-challenge` and the `_service._proto`
/// shape of a service record being what it is used for. A further one
/// arrives when something asks, as this one did.
fn record_name_label(label: &str) -> std::result::Result<(), String> {
    if let Some(offending) = label
        .chars()
        .find(|c| !c.is_ascii_alphanumeric() && *c != '-' && *c != '_')
    {
        return Err(format!(
            "its label {label:?} contains {offending:?}, and a record's name is letters, digits, \
             hyphens and underscores"
        ));
    }

    Ok(())
}

/// How many octets a name with no trailing dot occupies on the wire,
/// written out in full.
///
/// RFC 1035 section 2.3.4's arithmetic, in one place rather than in
/// each caller: a length octet before every label, the labels
/// themselves, and the root's zero at the end. So `lan` is five octets
/// and not three, which is the distinction the limit above is about and
/// the one a count of characters gets wrong.
///
/// Written out in full means no compression. A name in a message may
/// point at a suffix already written (RFC 1035 section 4.1.4), which
/// only ever makes it shorter, so this is an upper bound on what any
/// encoder will produce -- which is the property its other caller, the
/// bound on an option's value, is computed for.
pub(crate) fn dns_name_octets(name: &str) -> usize {
    name.split('.').map(|label| label.len() + 1).sum::<usize>() + 1
}

/// The canonical form of a record's owner name or an alias's target, or
/// a refusal naming what was wrong with it.
///
/// One of the two validators the write path has, and the one for a
/// name that is a name and nothing more: a static record's owner, and
/// the target a `cname` points at. An underscore in any label is
/// accepted here, per [`record_name_label`].
pub(crate) fn canonical_record_name(what: &'static str, value: &str) -> Result<String> {
    validate_name(what, value)?;

    canonicalise_dns_name(value, record_name_label)
        .map_err(|detail| Error::Invalid { what, detail })
}

/// The canonical form of a name that will be published as a host's
/// own, or a refusal naming what was wrong with it.
///
/// The other of the two, and the stricter: a binding's host name, the
/// name a client asks for in option 12, a name in a domain search
/// list, and **a zone's suffix**.
///
/// The suffix is the one caller of this pair that is neither a record's
/// name nor a host's, and it takes this rule deliberately. A zone's
/// suffix is what is appended to a one-label host name to make the name
/// teneral publishes for a binding or a lease, and RFC 1123 section 2.1
/// restricts a host name entire rather than its first label -- so a
/// suffix holding an underscore would make every host name the zone
/// publishes a name that cannot be a host name, which is exactly the
/// refusal the strict rule exists for. The relaxation that the alias
/// and the text record needed is per record name and is unaffected: a
/// zone whose suffix is letters, digits and hyphens publishes
/// `_acme-challenge` inside itself without difficulty.
///
/// What it costs is a zone whose suffix itself needs an underscore,
/// and nothing has asked for one. The configuration that looked as
/// though it had -- a per-name forward for `_acme-challenge` inside an
/// authoritative suffix, which the implementation this replaces spells
/// as a zone of its own -- is a forward override here and not a zone,
/// so the suffix it needs is the enclosing one.
pub(crate) fn canonical_host_name(what: &'static str, value: &str) -> Result<String> {
    validate_name(what, value)?;

    canonicalise_dns_name(value, host_name_label).map_err(|detail| Error::Invalid { what, detail })
}

/// The canonical form of a DNS name a caller is asking about, or
/// `None` for a value that is not a name at all.
///
/// A read is answered rather than refused, and the asymmetry with the
/// two functions above is the point. A query name arrives from the
/// wire, chosen by whoever sent the packet, and the front-end's
/// question is "what does this network hold for this name". A name no
/// zone could hold is answered with nothing held, because the
/// alternative is an unauthenticated byte on the wire reaching an error
/// path -- and a store that returned an error there would have the
/// front-end deciding what to do about a hostile name on its own.
///
/// The record name's character rule and not the host name's, because
/// this is the read a *query* reaches and the names it has to be able
/// to look up are the names the store can hold. A query for the text
/// record at `_acme-challenge.home.example` would otherwise be
/// answered as a name nothing holds, which is a record an operator
/// configured and no query could reach -- and the relaxation this
/// change is for would have been undone on the read path.
fn dns_name_read(value: &str) -> Option<String> {
    canonicalise_dns_name(value, record_name_label).ok()
}

/// The canonical form of a name a client asked to be called, or
/// nothing where what it sent is not one.
///
/// A read rather than a refusal, and the asymmetry is
/// [`dns_name_read`]'s for the same reason: the value arrives in an
/// unauthenticated packet, chosen by whoever sent it, and a front-end
/// whose only way to find out whether a name is usable was to provoke
/// an error would be a front-end with an error path a stranger can
/// reach. So this answers `None`, the name is dropped, and the lease
/// is granted anyway -- which is the ruling the reference
/// implementation was measured making about an option whose value
/// will not decode (`dhcp-undecodable-option-value-still-answered`),
/// and the ruling this project already makes about an attribute the
/// store would not hold as a selector value.
///
/// One label, which is the whole of the difference from the names an
/// operator writes. Everything else -- the hyphen rule, the sixty-three
/// octets -- is [`canonicalise_dns_name`]'s and is not restated here,
/// so there is one grammar in this crate rather than two that could
/// drift. The dot is refused before that function sees the value,
/// because what it would otherwise do with `kettle.` is strip the dot
/// and accept it, and with `me.lan` is accept a two-label name. That
/// refusal is the guarantee that matters most: the zone's suffix is
/// appended by whatever publishes the name, so a client that cannot
/// send a dot cannot place itself inside another zone, deeper in its
/// own, or at the top of one.
///
/// The character rule is the host name's, and deliberately not the
/// record name's that [`dns_name_read`] takes. A name a client asks for
/// is published as that host's own name, so RFC 1123 section 2.1
/// applies to it -- and an underscore is refused here even though the
/// reference implementation was measured accepting one from a client,
/// echoing it back, writing it to its lease file and publishing it
/// forward and reverse without a word in its log
/// (`dhcp-underscore-accepted-in-a-client-supplied-name`). That is
/// teneral choosing the specification over the reference's behaviour,
/// which the differential corpus records as a divergence rather than
/// omitting.
pub fn client_name(value: &str) -> Option<String> {
    if value.contains('.') {
        return None;
    }

    canonicalise_dns_name(value, host_name_label).ok()
}

/// The canonical form of a client's name for a write, or a refusal
/// naming what was wrong with it.
///
/// The write-path half of [`client_name`], and it exists for the
/// callers that are not a packet. A front-end drops a name it cannot
/// use and so never reaches this; a consumer writing a lease through
/// the store directly gets the sentence, which is the same division
/// [`canonical_host_name`] and [`dns_name_read`] draw for the names an
/// operator configures.
fn canonical_client_name(what: &'static str, value: &str) -> Result<String> {
    validate_name(what, value)?;

    if value.contains('.') {
        return Err(Error::Invalid {
            what,
            detail: format!(
                "{value:?} has more than one label, and a name published inside a zone is one \
                 label with that zone's suffix appended on the way out"
            ),
        });
    }

    canonicalise_dns_name(value, host_name_label).map_err(|detail| Error::Invalid { what, detail })
}

/// The name a lease is to be written with, canonical, or nothing.
pub(crate) fn canonical_lease_hostname(hostname: Option<&str>) -> Result<Option<String>> {
    match hostname {
        Some(hostname) => Ok(Some(canonical_client_name("client name", hostname)?)),
        None => Ok(None),
    }
}

/// The longest one character-string of a text record may be, in
/// octets.
///
/// RFC 1035 section 3.3: a character-string is a single length octet
/// followed by that many characters, so a longer string is one the
/// format has no way to describe. A text record carrying more than
/// this is written as several strings in one record, which is what the
/// format is for and what the reference implementation was measured
/// doing with two (`dns-txt-rdata-is-character-strings`).
const TXT_STRING_LIMIT: usize = 255;

/// The longest the whole rdata of one record may be, in octets.
///
/// `rdlength` is sixteen bits (RFC 1035 section 4.1.3), so a record
/// whose data exceeds this cannot say how long it is. Nothing a
/// household configures comes near it; it is here because the bound
/// exists and a store that did not hold a value to it would be storing
/// a record no answer could be built from.
const TXT_RDATA_LIMIT: usize = 65_535;

/// The record a type and the text an operator wrote describe, or a
/// sentence saying what is wrong with the text.
///
/// The one place a record's data is parsed, and therefore the one
/// place its canonical rendering is decided: everything the store
/// writes to the `rdata` column has been through here and back out
/// through [`RecordData::rdata`], so one configured record is one row.
/// That matters more for a record than for most values, because
/// `rdata` is a component of the table's primary key.
///
/// Exhaustive on the type, so a type this store comes to hold and has
/// no reading for does not compile.
pub(crate) fn parse_record_data(
    kind: RecordType,
    rdata: &str,
) -> std::result::Result<RecordData, String> {
    match kind {
        RecordType::A => rdata
            .parse()
            .map(RecordData::A)
            .map_err(|_| format!("{rdata:?} is not an IPv4 address")),
        // A target is a name and nothing more, so it takes the record
        // name's rule: an alias may point at `_acme-challenge.example`
        // as readily as at a host. It is deliberately not required to
        // be inside one of the network's zones -- a target outside them
        // is the case a chase stops at, answered with the alias alone.
        RecordType::Cname => canonicalise_dns_name(rdata, record_name_label).map(RecordData::Cname),
        RecordType::Txt => parse_character_strings(rdata).map(RecordData::Txt),
    }
}

/// The character-strings a text record's presentation form describes,
/// or a sentence saying what is wrong with it.
///
/// RFC 1035 section 5.1's syntax, read rather than invented: strings
/// separated by spaces, each either quoted or a bare run of
/// non-space characters, with `\"` and `\\` the two escapes a quoted
/// string may carry. An operator writing `hello` gets one string and
/// one writing `"one" "two"` gets two, which is the distinction the
/// format exists to make and the one the reference implementation was
/// measured carrying inside a single record.
///
/// Three refusals, each because the alternative is a record that is
/// stored and cannot be answered or cannot be read back.
///
/// A string over [`TXT_STRING_LIMIT`] octets, because the length
/// travels in one octet. The bound is octets and not characters: a
/// multibyte character costs what it costs on the wire, which is what
/// the length octet counts.
///
/// A control character anywhere, which RFC 1035 would have escaped as
/// `\DDD` and this does not. Two reasons, and the second is the one
/// that decides it: an operator typing a control character into a text
/// record is a configuration nothing has asked for, and admitting the
/// `\DDD` escape would admit octet sequences that are not text at all
/// -- which the column could hold and a `String` could not, so the
/// value would not survive being read back. A newline in particular is
/// how one log line becomes two that both look well-formed, which is
/// what `validate_name` refuses for the same reason.
///
/// And a list with nothing in it, because RFC 1035 section 3.3.14
/// makes the rdata one or more character-strings. `""` is a different
/// thing and is accepted: that is one string, empty, and one octet of
/// rdata.
fn parse_character_strings(value: &str) -> std::result::Result<Vec<String>, String> {
    let mut strings: Vec<String> = Vec::new();
    let mut characters = value.chars().peekable();

    loop {
        while characters.peek() == Some(&' ') {
            characters.next();
        }
        if characters.peek().is_none() {
            break;
        }

        let string = if characters.peek() == Some(&'"') {
            characters.next();
            let mut taken = String::new();
            loop {
                match characters.next() {
                    None => {
                        return Err(format!(
                            "its quoted string {taken:?} is never closed by a second quote"
                        ));
                    }
                    Some('"') => break,
                    Some('\\') => match characters.next() {
                        Some(escaped @ ('"' | '\\')) => taken.push(escaped),
                        Some(other) => {
                            return Err(format!(
                                "it escapes {other:?}, and the only escapes a string here \
                                 carries are a quote and a backslash"
                            ));
                        }
                        None => {
                            return Err("it ends in a backslash with nothing after it".to_owned());
                        }
                    },
                    Some(other) => taken.push(other),
                }
            }
            taken
        } else {
            let mut taken = String::new();
            while let Some(&character) = characters.peek() {
                if character == ' ' {
                    break;
                }
                if character == '"' || character == '\\' {
                    return Err(format!(
                        "it holds {character:?} inside an unquoted string; a string carrying \
                         one is written in quotes"
                    ));
                }
                taken.push(character);
                characters.next();
            }
            taken
        };

        if let Some(control) = string.chars().find(|character| character.is_control()) {
            return Err(format!(
                "its string {string:?} holds the control character {control:?}, which a record \
                 here does not carry"
            ));
        }

        if string.len() > TXT_STRING_LIMIT {
            return Err(format!(
                "its string {string:?} is {} octets long, and one character-string cannot \
                 exceed {TXT_STRING_LIMIT}; write a longer value as several strings",
                string.len()
            ));
        }

        strings.push(string);
    }

    if strings.is_empty() {
        return Err(
            "it holds no string at all, and a text record carries one or more of them".to_owned(),
        );
    }

    let rdata = strings.iter().map(|string| 1 + string.len()).sum::<usize>();
    if rdata > TXT_RDATA_LIMIT {
        return Err(format!(
            "its strings occupy {rdata} octets, and one record's data cannot exceed \
             {TXT_RDATA_LIMIT}"
        ));
    }

    Ok(strings)
}

/// A record's data in the one form the column holds, or a refusal
/// naming what was wrong with it.
///
/// Every write that takes a record goes through here, and the shape is
/// deliberately a round trip: the value is rendered and parsed again,
/// so what reaches the column is whatever [`parse_record_data`]
/// produces rather than whatever a caller built. That matters because
/// the type is public and a caller can construct a `RecordData`
/// directly -- `Cname("PRINTER.LAN.")` and `Txt` with a string too
/// long for a character-string are both representable, and neither is
/// something the column may hold. Canonicalising on the way in is what
/// keeps one configured record one row, `rdata` being a component of
/// the key, and it is where an operator is present to be told which
/// part of the value would not do.
pub(crate) fn canonical_record_data(data: &RecordData) -> Result<RecordData> {
    RecordData::parse(data.record_type(), &data.rdata())
}

/// A record's data as the column holds it for a read, or `None` for a
/// value no row could carry.
///
/// The read-path half of [`canonical_record_data`], and the asymmetry
/// is [`dns_name_read`]'s: a read is answered rather than refused, so
/// a caller asking about a record the store could not hold is told
/// that it holds none. The canonicalisation is the same, which is what
/// lets a caller ask with the spelling it typed and find the row the
/// write canonicalised.
fn record_data_read(data: &RecordData) -> Option<RecordData> {
    canonical_record_data(data).ok()
}

/// The longest an option's value may be, in octets.
///
/// The length travels in a single octet before the value (RFC 2132
/// section 2), so a longer value is one the format has no way to
/// describe. RFC 3396 says how to carry such a value anyway, by
/// splitting it across several instances of the same code that a
/// receiver concatenates; this store does not, and the reasoning is
/// where the refusal is written below.
const OPTION_VALUE_LIMIT: usize = 255;

/// What separates the entries of a list in an option's value.
const OPTION_LIST_SEPARATOR: char = ',';

/// What separates the routes of a classless static route option.
///
/// A route is itself three comma-separated parts, so its own
/// separator cannot be the comma: `0,0.0.0.0,192.168.1.3` is one
/// route and not three entries of something.
const OPTION_ROUTE_SEPARATOR: char = ';';

/// The longest prefix an IPv4 route can be described by.
const OPTION_PREFIX_LIMIT: u8 = 32;

/// What the store calls the thing it is refusing when a configured
/// option value will not do.
const OPTION_VALUE: &str = "DHCP option value";

/// The entries of a list an operator wrote, trimmed, or a sentence
/// saying why it is not a list.
///
/// Surrounding space is removed from each entry rather than refused,
/// because `192.168.1.1, 192.168.1.2` is what a person writes and the
/// rendering the column holds is produced here rather than typed. An
/// empty entry *is* refused: it is two values with nothing between
/// them, and guessing which of the two was meant is the kind of
/// silent repair this store exists not to do.
fn option_entries(value: &str, separator: char) -> std::result::Result<Vec<&str>, String> {
    if value.trim().is_empty() {
        return Err("it is empty, and an option with no value is an option not to set".to_owned());
    }

    let mut entries = Vec::new();
    for entry in value.split(separator) {
        let entry = entry.trim();
        if entry.is_empty() {
            return Err(format!(
                "it has an empty entry, so it is two values with {separator:?} and nothing \
                 between them"
            ));
        }

        entries.push(entry);
    }

    Ok(entries)
}

/// The addresses a list-of-addresses option carries, or a sentence
/// saying what is wrong with the list.
///
/// At least one, which `option_entries` guarantees, because an option
/// whose value is a list of nothing is a value the format can carry
/// -- the length is zero -- and an answer nobody can use: RFC 2132
/// gives each of these codes a minimum length of four and says the
/// length is a multiple of it.
///
/// The order is kept. These lists are in order of preference, so
/// sorting them would be the store quietly making an operator's
/// second resolver their first.
fn parse_address_list(value: &str) -> std::result::Result<Vec<Ipv4Addr>, String> {
    let mut addresses = Vec::new();
    for entry in option_entries(value, OPTION_LIST_SEPARATOR)? {
        let address = entry
            .parse()
            .map_err(|_| format!("{entry:?} is not an IPv4 address"))?;

        addresses.push(address);
    }

    Ok(addresses)
}

/// The names a domain search option carries, canonical, or a sentence
/// saying what is wrong with the list.
///
/// Through the same grammar every other name in this store goes
/// through, rather than a second one written here: a search name is a
/// domain name, so the labels, their length and the name's own length
/// are [`canonicalise_dns_name`]'s rules, and the lower case and the
/// stripped trailing dot are what make the stored value canonical.
///
/// The host name's character rule, which is the stricter of the two.
/// A search list is what a client appends to a name a person typed in
/// order to reach a host, and RFC 3397 section 2 carries the names in
/// RFC 1035 section 3.1's encoding of a host name -- so the relaxation
/// a record's owner name gets would admit a suffix no host could be
/// reached under.
fn parse_name_list(value: &str) -> std::result::Result<Vec<String>, String> {
    let mut names = Vec::new();
    for entry in option_entries(value, OPTION_LIST_SEPARATOR)? {
        names.push(canonicalise_dns_name(entry, host_name_label)?);
    }

    Ok(names)
}

/// The routes a classless static route option carries, or a sentence
/// saying what is wrong with them.
///
/// Each route is `<prefix-length>,<destination>,<router>`, which is
/// the order RFC 3442 section 2 puts them on the wire in, and the
/// routes are separated from one another by a semicolon.
///
/// Two things are refused rather than repaired. A prefix longer than
/// 32 is not a prefix of an IPv4 address at all. And a destination
/// with bits set below its prefix is a destination the wire format
/// cannot carry: only the significant octets travel, so the rest
/// would be silently dropped and the route the client installed would
/// not be the route the operator wrote.
fn parse_route_list(value: &str) -> std::result::Result<Vec<ClasslessRoute>, String> {
    let mut routes = Vec::new();
    for entry in option_entries(value, OPTION_ROUTE_SEPARATOR)? {
        let mut parts = entry.split(OPTION_LIST_SEPARATOR);
        let (Some(prefix), Some(destination), Some(router), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(format!(
                "{entry:?} is not a prefix length, a destination and a router separated by \
                 {OPTION_LIST_SEPARATOR:?}"
            ));
        };

        let prefix_length: u8 = prefix
            .trim()
            .parse()
            .map_err(|_| format!("{prefix:?} is not a prefix length"))?;
        if prefix_length > OPTION_PREFIX_LIMIT {
            return Err(format!(
                "its prefix length {prefix_length} is longer than the {OPTION_PREFIX_LIMIT} bits \
                 of an IPv4 address"
            ));
        }

        let destination: Ipv4Addr = destination
            .trim()
            .parse()
            .map_err(|_| format!("{destination:?} is not an IPv4 address"))?;
        let router: Ipv4Addr = router
            .trim()
            .parse()
            .map_err(|_| format!("{router:?} is not an IPv4 address"))?;

        // The bits below the prefix, which the wire format has nowhere
        // to put. A prefix of zero has no significant octets at all,
        // which is the default route and the case worth getting right.
        let significant = match prefix_length {
            0 => 0,
            bits => u32::MAX << (32 - u32::from(bits)),
        };
        if u32::from(destination) & !significant != 0 {
            return Err(format!(
                "its destination {destination} has bits set below its /{prefix_length}, and only \
                 the significant octets of a destination travel on the wire"
            ));
        }

        routes.push(ClasslessRoute {
            prefix_length,
            destination,
            router,
        });
    }

    Ok(routes)
}

/// The value an operator wrote for `code`, parsed, or a sentence
/// saying what is wrong with it.
///
/// One function per shape above, chosen by the code, because the code
/// is what says how to read the text: `192.168.1.3` is an address
/// under code 3 and not a name under code 119, and a store that
/// parsed by looking at the value rather than at the code would be
/// guessing at what an operator meant.
///
/// The length bound is applied here, over every shape, so that the
/// read path gets it too: a row too long for an option is a row this
/// store never wrote, and the read reports a malformed database rather
/// than handing a front-end a value it cannot write.
pub(crate) fn parse_dhcp_option_value(
    code: DhcpOptionCode,
    value: &str,
) -> std::result::Result<DhcpOptionValue, String> {
    let parsed = match code.shape() {
        DhcpOptionShape::Addresses => DhcpOptionValue::Addresses(parse_address_list(value)?),
        DhcpOptionShape::Names => DhcpOptionValue::Names(parse_name_list(value)?),
        DhcpOptionShape::Routes => DhcpOptionValue::Routes(parse_route_list(value)?),
    };

    // Refused rather than split across several instances of the code
    // per RFC 3396. The function that writes an answer's bytes is
    // infallible, and there are two ways to keep it so: split a long
    // value where the bytes are written, which puts a second encoding
    // and a length computation inside the one function a hostile
    // client's packet reaches, or refuse here, where an operator is
    // standing and can be told which value was too long. The
    // reference implementation was measured refusing the same
    // configuration at the same limit and declining to start, so this
    // is a match rather than a divergence.
    let octets = parsed.encoded_len();
    if octets > OPTION_VALUE_LIMIT {
        return Err(format!(
            "it occupies {octets} octets, and an option's value cannot exceed \
             {OPTION_VALUE_LIMIT}"
        ));
    }

    Ok(parsed)
}

/// The value an operator is configuring for `code`, parsed and
/// canonical, or a refusal naming the code and what was wrong.
///
/// [`canonical_record_name`]'s bargain, for a different kind of value: a
/// value the front-end could not encode is refused at the boundary,
/// at the moment an operator is present to be told, rather than
/// stored and discovered by whatever tried to build a packet out of
/// it. There is no read-path counterpart, and the asymmetry a query
/// name needs does not arise here -- nothing on the wire configures
/// one of these, so no stranger's bytes reach this path.
pub(crate) fn canonical_dhcp_option_value(
    code: DhcpOptionCode,
    value: &str,
) -> Result<DhcpOptionValue> {
    parse_dhcp_option_value(code, value).map_err(|detail| Error::Invalid {
        what: OPTION_VALUE,
        detail: format!("for the DHCP option {code}, {detail}"),
    })
}

/// The largest TTL a record may be given.
///
/// RFC 2181 section 8: the field is 32 bits but the top bit must be
/// zero, and a receiver is to treat a larger value as zero. So a
/// number above this is one an operator could write, read back, and
/// see every resolver on the internet interpret as "do not cache this
/// at all" -- the opposite of what a large TTL asks for, which is
/// exactly the kind of silently wrong answer this store exists to
/// refuse.
const TTL_SECONDS_LIMIT: i64 = i32::MAX as i64;

/// Refuse a TTL that is not one a record could carry.
///
/// The column carries both bounds too, and this is not a duplicate of
/// them for the reason `validate_lease_seconds` is not: the
/// constraint is what holds if something writes the table without
/// coming through here, and it reports a violated CHECK rather than
/// which value was wrong and why.
///
/// Zero is accepted, and it is not an oversight. A record that may
/// stop being true between one query and the next has to be able to
/// say so, and zero is how the protocol says it.
fn validate_ttl_seconds(value: i64) -> Result<()> {
    if value < 0 {
        return Err(Error::Invalid {
            what: "record TTL",
            detail: format!(
                "it is {value} seconds, and a cache cannot hold something for less \
                             than no time"
            ),
        });
    }

    if value > TTL_SECONDS_LIMIT {
        return Err(Error::Invalid {
            what: "record TTL",
            detail: format!(
                "it is {value} seconds, and a TTL above {TTL_SECONDS_LIMIT} is one every \
                 resolver reads as zero"
            ),
        });
    }

    Ok(())
}

/// The longest a network may hold an address for.
///
/// Not a number this store has an opinion about: it is the largest
/// value the field a duration reaches a client in can carry. A longer
/// lease would be one an operator could set, read back, and never see
/// take effect.
const LEASE_SECONDS_LIMIT: i64 = u32::MAX as i64;

/// The shortest lease an answer can be derived from.
///
/// A client is told three numbers: how long the lease runs, and when
/// to start renewing and rebinding, which the front-end derives as
/// half and seven-eighths of it. Below two seconds both derived
/// numbers come out as zero, which tells a client to renew
/// immediately and gives it no interval to do it in -- an answer no
/// client can act on, which is the same reason zero itself is
/// refused. The arithmetic belongs to the front-end; the bound is
/// here because this is where an operator's number arrives.
const LEASE_SECONDS_FLOOR: i64 = 2;

/// Refuse a lease time that is not a duration a client could be given.
///
/// Three bounds, and the column carries two of them: this is not a
/// duplicate of those, because the constraint is what holds if
/// something writes the table without coming through here, and it
/// reports a violated CHECK rather than which value was wrong and why.
/// An operator who typed a number gets the sentence; the database
/// keeps the guarantee.
///
/// The floor is the bound the column does not carry, and saying so is
/// the point of this paragraph. SQLite cannot tighten a CHECK on an
/// existing column -- the constraint can only be replaced by rebuilding
/// the table, which for this one means copying the table every other
/// resource references -- and the value it would guard against is one
/// no caller can reach, the control API being the only writer. What
/// backs the floor instead is the front-end: the layer that derives
/// the renewal and rebinding times refuses a lease it cannot derive
/// them from, so a row of one second written around this function is
/// not served to a client either.
fn validate_lease_seconds(value: i64) -> Result<()> {
    if value <= 0 {
        return Err(Error::Invalid {
            what: "lease time",
            detail: format!("it is {value} seconds, and an address is held for some time"),
        });
    }

    if value < LEASE_SECONDS_FLOOR {
        return Err(Error::Invalid {
            what: "lease time",
            detail: format!(
                "it is {value} seconds, and the renewal and rebinding times derived from a \
                 lease that short are both zero; the shortest lease a client can be told \
                 what to do with is {LEASE_SECONDS_FLOOR}"
            ),
        });
    }

    if value > LEASE_SECONDS_LIMIT {
        return Err(Error::Invalid {
            what: "lease time",
            detail: format!(
                "it is {value} seconds, and the longest a client can be told is \
                 {LEASE_SECONDS_LIMIT}"
            ),
        });
    }

    Ok(())
}

/// Turn an address out of an INTEGER column back into an address.
///
/// The column's CHECK constraints make an out-of-range value
/// impossible, so this says so rather than clamping: a number outside
/// the unsigned 32-bit space in an address column means something
/// other than this code has been writing the table, and guessing
/// which address was meant is exactly the silently wrong answer the
/// store is built to avoid.
pub(crate) fn address_from_row(stored: i64) -> Result<Ipv4Addr> {
    let value = u32::try_from(stored).map_err(|_| Error::Malformed {
        detail: format!("it holds {stored} in an address column, which is not an IPv4 address"),
    })?;

    Ok(Ipv4Addr::from(value))
}

/// Wrap an engine error with what was being done.
pub(crate) fn storage(context: &'static str) -> impl FnOnce(rusqlite::Error) -> Error {
    move |error| Error::storage(context, error)
}

/// Whether an engine error is a constraint the schema declared doing
/// its job.
fn is_constraint(error: &rusqlite::Error) -> bool {
    matches!(
        error,
        rusqlite::Error::SqliteFailure(failure, _)
            if failure.code == rusqlite::ErrorCode::ConstraintViolation
    )
}

/// What every read inside one network needs besides the connection.
///
/// A struct rather than three more parameters, for the same reason
/// [`Writing`] is one: these are the same three values for every read
/// a caller makes, and a signature that repeats them invites a call
/// site to pass one network to the statement and another to the
/// check.
///
/// The check is the point of the third field. Every row these reads
/// return carries the network it came from, and that value is
/// compared with `network` before the row becomes an answer -- so a
/// statement that lost its scoping refuses to answer rather than
/// answering out of the wrong network.
pub(crate) struct Reading<'a> {
    /// The epoch every cursor on a returned row belongs to.
    pub(crate) epoch: &'a Epoch,
    /// The network the caller asked about.
    pub(crate) network: &'a str,
    /// The comparison every returned row passes.
    pub(crate) guard: &'a CrossNetworkGuard,
}

impl<'a> Reading<'a> {
    /// Refuse a row that came from a network other than the one asked
    /// about.
    pub(crate) fn guard<F>(&self, found: &str, kind: &'static str, id: F) -> Result<()>
    where
        F: FnOnce() -> String,
    {
        self.guard.check(self.network, found, kind, id)
    }
}

// ---------------------------------------------------------------------
// Reads.
//
// Every one of these is answered from the connection it is given, so
// a connection inside a read transaction answers all of them at the
// same position. None of them starts a transaction of its own, which
// is what makes that true.
//
// Every read that names a network takes a `Reading` and passes each
// row it materialises through its guard. Today most of those
// comparisons cannot fail, the statements naming the network in their
// own `WHERE` clauses, and they are made anyway: the comparison costs
// one string equality and it is what stands between a dropped clause
// or a rotated parameter list and an answer out of the wrong network.
// ---------------------------------------------------------------------

/// Every network, by name.
pub(crate) fn networks(conn: &Connection, epoch: &Epoch) -> Result<Vec<Network>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT name, lease_seconds, accept_client_names, cursor_seq, written_by FROM network
             ORDER BY name",
        )
        .map_err(storage("preparing a read of the networks"))?;

    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, bool>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(storage("reading the networks"))?;

    let mut networks = Vec::new();
    for row in rows {
        let (name, lease_seconds, accept_client_names, cursor_seq, written_by) =
            row.map_err(storage("reading a network"))?;
        networks.push(Network {
            name,
            lease_seconds,
            accept_client_names,
            cursor: Cursor::from_row(epoch, cursor_seq)?,
            written_by,
        });
    }

    Ok(networks)
}

/// One network, or nothing.
///
/// The only network-named read that takes no [`Reading`], and the
/// reason is that there is nothing here for a guard to compare. A
/// network's identity *is* its name, so the row either is the one
/// asked for or is not returned; there is no second value that could
/// disagree with the first.
pub(crate) fn network(conn: &Connection, epoch: &Epoch, name: &str) -> Result<Option<Network>> {
    let found: Option<(i64, bool, i64, String)> = conn
        .query_row(
            "SELECT lease_seconds, accept_client_names, cursor_seq, written_by FROM network
             WHERE name = ?1",
            params![name],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(storage("reading a network"))?;

    match found {
        Some((lease_seconds, accept_client_names, cursor_seq, written_by)) => Ok(Some(Network {
            name: name.to_owned(),
            lease_seconds,
            accept_client_names,
            cursor: Cursor::from_row(epoch, cursor_seq)?,
            written_by,
        })),
        None => Ok(None),
    }
}

/// Every interface one network has claimed.
pub(crate) fn attachments(conn: &Connection, reading: &Reading<'_>) -> Result<Vec<Attachment>> {
    let network = reading.network;
    let mut statement = conn
        .prepare_cached(
            "SELECT namespace, ifname, network, cursor_seq, written_by FROM attachment
             WHERE network = ?1 ORDER BY namespace, ifname",
        )
        .map_err(storage("preparing a read of a network's attachments"))?;

    let rows = statement
        .query_map(params![network], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(storage("reading a network's attachments"))?;

    let mut attachments = Vec::new();
    for row in rows {
        let (namespace, ifname, network, cursor_seq, written_by) =
            row.map_err(storage("reading an attachment"))?;
        reading.guard(&network, ATTACHMENT, || attachment_id(&namespace, &ifname))?;
        attachments.push(Attachment {
            network,
            namespace,
            ifname,
            cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
            written_by,
        });
    }

    Ok(attachments)
}

/// One network's claim on one interface, or nothing.
///
/// Scoped in the statement rather than filtered afterwards, so an
/// interface another network holds is absent here rather than
/// returned and then rejected.
pub(crate) fn attachment(
    conn: &Connection,
    reading: &Reading<'_>,
    namespace: &str,
    ifname: &str,
) -> Result<Option<Attachment>> {
    // The network column is selected rather than taken from the
    // question, which is what gives the guard below something to
    // compare. Reading it back costs a string per row and is the
    // difference between a check and an assumption.
    let found: Option<(String, i64, String)> = conn
        .query_row(
            "SELECT network, cursor_seq, written_by FROM attachment
             WHERE namespace = ?1 AND ifname = ?2 AND network = ?3",
            params![namespace, ifname, reading.network],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(storage("reading an attachment"))?;

    match found {
        Some((network, cursor_seq, written_by)) => {
            reading.guard(&network, ATTACHMENT, || attachment_id(namespace, ifname))?;

            Ok(Some(Attachment {
                network,
                namespace: namespace.to_owned(),
                ifname: ifname.to_owned(),
                cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
                written_by,
            }))
        }
        None => Ok(None),
    }
}

/// Which network holds an interface, if any does.
///
/// The one read in the crate that names no network, because its
/// answer is a network. It is also the read the write path uses to
/// name the conflicting party when a claim is refused.
pub(crate) fn interface_owner(
    conn: &Connection,
    epoch: &Epoch,
    namespace: &str,
    ifname: &str,
) -> Result<Option<Attachment>> {
    let found: Option<(String, i64, String)> = conn
        .query_row(
            "SELECT network, cursor_seq, written_by FROM attachment
             WHERE namespace = ?1 AND ifname = ?2",
            params![namespace, ifname],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(storage("reading which network holds an interface"))?;

    match found {
        Some((network, cursor_seq, written_by)) => Ok(Some(Attachment {
            network,
            namespace: namespace.to_owned(),
            ifname: ifname.to_owned(),
            cursor: Cursor::from_row(epoch, cursor_seq)?,
            written_by,
        })),
        None => Ok(None),
    }
}

/// Every range a network owns, lowest address first.
pub(crate) fn address_ranges(
    conn: &Connection,
    reading: &Reading<'_>,
) -> Result<Vec<AddressRange>> {
    let network = reading.network;
    let mut statement = conn
        .prepare_cached(
            "SELECT name, first_address, last_address, network, cursor_seq, written_by
             FROM address_range WHERE network = ?1 ORDER BY first_address",
        )
        .map_err(storage("preparing a read of a network's ranges"))?;

    let rows = statement
        .query_map(params![network], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .map_err(storage("reading a network's ranges"))?;

    let mut ranges = Vec::new();
    for row in rows {
        let (name, first, last, network, cursor_seq, written_by) =
            row.map_err(storage("reading an address range"))?;
        reading.guard(&network, RANGE, || name.clone())?;
        ranges.push(AddressRange {
            network,
            name,
            first: address_from_row(first)?,
            last: address_from_row(last)?,
            cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
            written_by,
        });
    }

    Ok(ranges)
}

/// One of a network's ranges, or nothing.
pub(crate) fn address_range(
    conn: &Connection,
    reading: &Reading<'_>,
    name: &str,
) -> Result<Option<AddressRange>> {
    let found: Option<(String, i64, i64, i64, String)> = conn
        .query_row(
            "SELECT network, first_address, last_address, cursor_seq, written_by
             FROM address_range WHERE network = ?1 AND name = ?2",
            params![reading.network, name],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(storage("reading an address range"))?;

    match found {
        Some((network, first, last, cursor_seq, written_by)) => {
            reading.guard(&network, RANGE, || name.to_owned())?;

            Ok(Some(AddressRange {
                network,
                name: name.to_owned(),
                first: address_from_row(first)?,
                last: address_from_row(last)?,
                cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
                written_by,
            }))
        }
        None => Ok(None),
    }
}

/// Every binding one network has configured.
///
/// Ordered by the key, which is the selector's kind and then its
/// value, rather than by the precedence between kinds. Precedence is
/// a property of a lookup and not of a network's configuration: a
/// listing is what an operator reads to see what is configured, and
/// the order a client's attributes would be consulted in says nothing
/// about a set of bindings that may not overlap at all.
pub(crate) fn bindings(conn: &Connection, reading: &Reading<'_>) -> Result<Vec<Binding>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT selector_kind, selector_value, address, hostname, network, cursor_seq,
                    written_by
             FROM binding WHERE network = ?1 ORDER BY selector_kind, selector_value",
        )
        .map_err(storage("preparing a read of a network's bindings"))?;

    let rows = statement
        .query_map(params![reading.network], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, i64>(5)?,
                row.get::<_, String>(6)?,
            ))
        })
        .map_err(storage("reading a network's bindings"))?;

    let mut bindings = Vec::new();
    for row in rows {
        let (kind, value, address, hostname, network, cursor_seq, written_by) =
            row.map_err(storage("reading a binding"))?;
        let selector = Selector::from_row(&kind, value)?;
        reading.guard(&network, BINDING, || binding_id(&selector))?;
        bindings.push(Binding {
            network,
            selector,
            address: address_from_row(address)?,
            hostname,
            cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
            written_by,
        });
    }

    Ok(bindings)
}

/// The binding configured against one selector in one network, or
/// nothing.
///
/// This is the single probe every lookup is built from, and the only
/// statement in the crate that reads the binding table by its key.
/// Both halves of the key's scoping matter: the network is in the
/// `WHERE` clause, so another network's binding cannot be returned,
/// and the network is read back out of the row, so one that somehow
/// was would be refused rather than served.
pub(crate) fn binding(
    conn: &Connection,
    reading: &Reading<'_>,
    selector: &Selector,
) -> Result<Option<Binding>> {
    let found: Option<(String, i64, Option<String>, i64, String)> = conn
        .query_row(
            "SELECT network, address, hostname, cursor_seq, written_by FROM binding
             WHERE network = ?1 AND selector_kind = ?2 AND selector_value = ?3",
            params![reading.network, selector.kind().as_str(), selector.value()],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                ))
            },
        )
        .optional()
        .map_err(storage("reading a binding"))?;

    match found {
        Some((network, address, hostname, cursor_seq, written_by)) => {
            reading.guard(&network, BINDING, || binding_id(selector))?;

            Ok(Some(Binding {
                network,
                selector: selector.clone(),
                address: address_from_row(address)?,
                hostname,
                cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
                written_by,
            }))
        }
        None => Ok(None),
    }
}

/// Which of a network's bindings applies to a client presenting this
/// identity.
///
/// The one matcher in the crate. Every way of asking the question --
/// a read within a network, a read that also names the interface the
/// client arrived on, and the explain operation that starts from an
/// interface and resolves the network itself -- comes through here,
/// so the answer cannot depend on which of them was asked and the
/// front-ends cannot grow a second implementation of the precedence.
///
/// It walks the client's selectors in precedence order and returns
/// the first that has a binding, which makes the match the
/// highest-precedence one by construction rather than by a sort that
/// could be written wrongly. The cost is up to one indexed probe per
/// attribute the client presented -- five at the very most, each on a
/// primary key -- which is a trade worth making for a loop whose
/// order is visible in one place and cannot be hidden inside a SQL
/// `ORDER BY` that disagrees with the published documentation.
///
/// The returned binding carries the selector it was found under, so
/// "which selector matched" is part of the answer and not a second
/// question.
pub(crate) fn lookup_binding(
    conn: &Connection,
    reading: &Reading<'_>,
    identity: &ClientIdentity,
) -> Result<Option<Binding>> {
    for selector in identity.selectors() {
        if let Some(found) = binding(conn, reading, &selector)? {
            return Ok(Some(found));
        }
    }

    Ok(None)
}

/// Which of this network's bindings applies to a client presenting
/// this identity on this interface, where the caller has asserted
/// that the interface belongs to the network.
///
/// The assertion is the whole difference from [`lookup_binding`], and
/// it is the read where the cross-network guard can fire from the
/// data rather than from a defect. The network comes from the caller
/// -- a path that names it, or a request context -- and the
/// interface's network comes from the store, so the two can disagree.
/// A request whose arrival interface resolves to one network while
/// the answer would come from another is precisely the quantity the
/// specification asks to be counted, and serving an answer anyway
/// would be the leak this store exists to prevent.
///
/// An interface no network has claimed is not found rather than
/// refused: nothing crossed between networks, and the fault is a
/// different one.
///
/// Note how this differs from [`attachment`], which answers `None`
/// for an interface another network holds. That read asks whether a
/// network has an interface, and no is a legitimate answer. This one
/// asserts that it does in order to be answered for a client on it,
/// and a false premise there has to be refused rather than quietly
/// turned into "no binding".
pub(crate) fn lookup_binding_on_interface(
    conn: &Connection,
    reading: &Reading<'_>,
    namespace: &str,
    ifname: &str,
    identity: &ClientIdentity,
) -> Result<Option<Binding>> {
    let holder = interface_owner(conn, reading.epoch, namespace, ifname)?.ok_or_else(|| {
        Error::NotFound {
            kind: ATTACHMENT,
            id: format!(
                "{} in the network {}",
                attachment_id(namespace, ifname),
                reading.network
            ),
        }
    })?;

    reading.guard(&holder.network, ATTACHMENT, || {
        attachment_id(namespace, ifname)
    })?;

    lookup_binding(conn, reading, identity)
}

/// What the store would answer a client presenting this identity on
/// this interface, and how it got there.
///
/// Store-global, because it takes no network and its answer includes
/// one: it starts where the datapath starts, with an interface, and
/// the first thing it does is the resolution step the datapath
/// performs before anything is scoped. An operator whose binding is
/// not being matched needs that step reported as much as the match
/// itself -- an interface attached to the wrong network, or to none,
/// looks exactly like a binding that does not match.
///
/// This is not a second implementation of the lookup. It resolves the
/// interface, then calls the same matcher every other form of the
/// question calls, and reports what that matcher was given along with
/// what it returned.
pub(crate) fn explain(
    conn: &Connection,
    epoch: &Epoch,
    guard: &CrossNetworkGuard,
    at: &Cursor,
    namespace: &str,
    ifname: &str,
    identity: &ClientIdentity,
) -> Result<Explanation> {
    let considered = identity.selectors();
    let holder = interface_owner(conn, epoch, namespace, ifname)?;

    let matched = match &holder {
        Some(attachment) => {
            let reading = Reading {
                epoch,
                network: &attachment.network,
                guard,
            };

            lookup_binding(conn, &reading, identity)?
        }
        // No network has claimed the interface, so there is no
        // network whose bindings could be consulted. Reported as a
        // network of `None` rather than as an error, because that is
        // the diagnosis: a client arriving here would be answered by
        // nobody, and an operator who expected otherwise has found
        // the fault without having to send a packet.
        None => None,
    };

    Ok(Explanation {
        namespace: namespace.to_owned(),
        ifname: ifname.to_owned(),
        network: holder.map(|attachment| attachment.network),
        matched,
        considered,
        cursor: at.clone(),
    })
}

/// Every zone one network publishes, most specific first.
///
/// The order is chosen rather than incidental, and it is the order the
/// question "which of this network's zones covers this name" is
/// answered in. A zone whose suffix is inside another's is strictly
/// longer than it -- `guest.lan` cannot be shorter than `lan` -- so
/// sorting by length descending puts the narrower statement first, and
/// the first zone whose suffix a name ends in is the most specific one
/// by construction rather than by a comparison each caller writes
/// again. The suffix breaks ties, so the order is total and a test
/// sees the same list every time.
pub(crate) fn zones(conn: &Connection, reading: &Reading<'_>) -> Result<Vec<Zone>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT suffix, ttl_seconds, network, cursor_seq, written_by FROM zone
             WHERE network = ?1 ORDER BY length(suffix) DESC, suffix",
        )
        .map_err(storage("preparing a read of a network's zones"))?;

    let rows = statement
        .query_map(params![reading.network], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(storage("reading a network's zones"))?;

    let mut zones = Vec::new();
    for row in rows {
        let (suffix, ttl_seconds, network, cursor_seq, written_by) =
            row.map_err(storage("reading a zone"))?;
        reading.guard(&network, ZONE, || suffix.clone())?;
        zones.push(Zone {
            network,
            suffix,
            ttl_seconds,
            cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
            written_by,
        });
    }

    Ok(zones)
}

/// One of a network's zones, or nothing.
pub(crate) fn zone(conn: &Connection, reading: &Reading<'_>, suffix: &str) -> Result<Option<Zone>> {
    let Some(suffix) = dns_name_read(suffix) else {
        return Ok(None);
    };

    let found: Option<(String, i64, i64, String)> = conn
        .query_row(
            "SELECT network, ttl_seconds, cursor_seq, written_by FROM zone
             WHERE network = ?1 AND suffix = ?2",
            params![reading.network, suffix],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(storage("reading a zone"))?;

    match found {
        Some((network, ttl_seconds, cursor_seq, written_by)) => {
            reading.guard(&network, ZONE, || suffix.clone())?;

            Ok(Some(Zone {
                network,
                suffix,
                ttl_seconds,
                cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
                written_by,
            }))
        }
        None => Ok(None),
    }
}

/// Turn the rows of a static record read into the records themselves.
///
/// One function for the three reads below, so that the guard every
/// row passes and the parsing of the two columns that make up a
/// record's data happen in one place: a read that built a record its
/// own way could hand back one whose type and data disagree, which is
/// the state [`RecordData`] exists to make unrepresentable.
fn static_records_from(
    statement: &mut rusqlite::CachedStatement<'_>,
    reading: &Reading<'_>,
    parameters: &[&dyn rusqlite::ToSql],
) -> Result<Vec<StaticRecord>> {
    let rows = statement
        .query_map(parameters, |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, String>(5)?,
            ))
        })
        .map_err(storage("reading a network's static records"))?;

    let mut records = Vec::new();
    for row in rows {
        let (name, record_type, rdata, network, cursor_seq, written_by) =
            row.map_err(storage("reading a static record"))?;
        let data = RecordData::from_row(&record_type, &rdata)?;
        reading.guard(&network, STATIC_RECORD, || static_record_id(&name, &data))?;
        records.push(StaticRecord {
            network,
            name,
            data,
            cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
            written_by,
        });
    }

    Ok(records)
}

/// The columns every static record read selects, in the order
/// [`static_records_from`] reads them.
const STATIC_RECORD_COLUMNS: &str = "name, type, rdata, network, cursor_seq, written_by";

/// Every record an operator wrote into one network's zones.
///
/// In the order of the key, which is the name and then the type and
/// the data, rather than in any order a lookup would walk: this is
/// what an operator reads to see what is configured, and a name's
/// several records are a set rather than a precedence.
pub(crate) fn static_records(
    conn: &Connection,
    reading: &Reading<'_>,
) -> Result<Vec<StaticRecord>> {
    let mut statement = conn
        .prepare_cached(&format!(
            "SELECT {STATIC_RECORD_COLUMNS} FROM static_record
             WHERE network = ?1 ORDER BY name, type, rdata"
        ))
        .map_err(storage("preparing a read of a network's static records"))?;

    static_records_from(&mut statement, reading, params![reading.network])
}

/// Every record one network holds for one name.
///
/// This is the probe a forward query is answered from, and the reason
/// it answers with a list rather than a record: one name legitimately
/// holds several, which is what the table's key was widened to allow.
/// A name that is not a name at all comes back empty rather than
/// refused -- see [`dns_name_read`], because this is the read a packet
/// from the wire reaches.
pub(crate) fn static_records_named(
    conn: &Connection,
    reading: &Reading<'_>,
    name: &str,
) -> Result<Vec<StaticRecord>> {
    let Some(name) = dns_name_read(name) else {
        return Ok(Vec::new());
    };

    let mut statement = conn
        .prepare_cached(&format!(
            "SELECT {STATIC_RECORD_COLUMNS} FROM static_record
             WHERE network = ?1 AND name = ?2 ORDER BY type, rdata"
        ))
        .map_err(storage("preparing a read of one name's static records"))?;

    static_records_from(&mut statement, reading, params![reading.network, name])
}

/// Every name one network answers for an address.
///
/// The probe a reverse query is answered from, and the one read of
/// this table the key cannot serve -- the name leads the key, and a
/// reverse query has the address. The index that serves it leads with
/// the network, as every index in this schema does, and the statement
/// names the network too: an index on the data alone would answer
/// which network holds an address, and two networks legitimately hold
/// the same one.
///
/// It asks about an address record specifically, because an address is
/// what reverses. The type and the rendering are taken from a
/// [`RecordData`] built here rather than written out, so the probe
/// compares the same text the write stored.
pub(crate) fn static_records_for_address(
    conn: &Connection,
    reading: &Reading<'_>,
    address: Ipv4Addr,
) -> Result<Vec<StaticRecord>> {
    let data = RecordData::A(address);

    let mut statement = conn
        .prepare_cached(&format!(
            "SELECT {STATIC_RECORD_COLUMNS} FROM static_record
             WHERE network = ?1 AND type = ?2 AND rdata = ?3 ORDER BY name"
        ))
        .map_err(storage("preparing a read of the names an address answers"))?;

    static_records_from(
        &mut statement,
        reading,
        params![reading.network, data.record_type().as_str(), data.rdata()],
    )
}

/// One static record of one network, or nothing.
///
/// The whole of the record's identity is the question, because the
/// whole of it is its identity: there is no part of a static record
/// that can be changed, so a caller holding one is holding the thing
/// itself and this read is how it finds out whether the store still
/// does.
pub(crate) fn static_record(
    conn: &Connection,
    reading: &Reading<'_>,
    name: &str,
    data: &RecordData,
) -> Result<Option<StaticRecord>> {
    let Some(name) = dns_name_read(name) else {
        return Ok(None);
    };
    let Some(data) = record_data_read(data) else {
        return Ok(None);
    };

    let mut statement = conn
        .prepare_cached(&format!(
            "SELECT {STATIC_RECORD_COLUMNS} FROM static_record
             WHERE network = ?1 AND name = ?2 AND type = ?3 AND rdata = ?4"
        ))
        .map_err(storage("preparing a read of a static record"))?;

    let mut found = static_records_from(
        &mut statement,
        reading,
        params![
            reading.network,
            name,
            data.record_type().as_str(),
            data.rdata()
        ],
    )?;

    Ok(found.pop())
}

// ---------------------------------------------------------------------
// Which name a network answers with.
//
// Three sources can supply one name -- a record an operator wrote, a
// binding's hostname, and the name a client asked to be called -- and
// they are in that precedence order. The order is applied here, where
// a name is *read*, and nowhere else.
//
// That placement is the design rather than an implementation detail.
// Applied on the write path instead, the store would have to refuse a
// lease's name that a binding later claimed, and a binding configured
// after a lease had taken the name could not take the name back
// without something walking the lease table; the loser's name would
// also be gone from the row, so a holder going away would not give it
// back. Here, each read asks the same question of a position in the
// store's order and gets the answer that is true at that position,
// and every change of mind -- a binding written, a record written, a
// lease lapsing, the network's switch turned off -- takes effect on
// the next query with nothing swept and nothing restarted.
// ---------------------------------------------------------------------

/// What a set of static records answers with, and the furthest on of
/// their positions.
///
/// Every record is carried through whatever its type, and the order is
/// the one the read already produced -- by type and then by data,
/// which is the table's key. The filtering by type belongs to the
/// caller that has a question about a type: an address query, a text
/// query, a reverse probe. A function here that kept only the
/// addresses would be the place a second record type goes missing
/// without anything saying so, which is what this one used to be.
fn records_of(records: &[StaticRecord]) -> (Vec<RecordData>, Option<Cursor>) {
    let mut held = Vec::with_capacity(records.len());
    let mut furthest: Option<Cursor> = None;

    for record in records {
        held.push(record.data.clone());

        if furthest
            .as_ref()
            .is_none_or(|held| held.sequence() < record.cursor.sequence())
        {
            furthest = Some(record.cursor.clone());
        }
    }

    (held, furthest)
}

/// Who holds the one-label name `name` in this network, if anybody.
///
/// This is the precedence itself: a record an operator wrote into one
/// of the network's zones, then a binding with this hostname, then the
/// live lease that got the name first. The first of those that holds
/// it is the whole answer, and the others are not consulted -- a name
/// is one name, so there is no merging of two origins and no order in
/// which two of them could both be true.
///
/// The DHCPv4 front-end asks this to decide whether to echo a client's
/// name back in an acknowledgement: a client is told it holds a name
/// only where the answer to this question is its own lease. Telling it
/// otherwise is what the reference implementation was measured doing
/// to the client it had just dispossessed
/// (`dns-client-name-collision-dispossesses-the-incumbent`), and the
/// echo is the half of that defect a client can see.
///
/// A name that is not one label, or not a name at all, is nobody's
/// rather than a refusal: the value comes off the wire. See
/// [`client_name`].
pub(crate) fn client_name_holder(
    conn: &Connection,
    reading: &Reading<'_>,
    now: i64,
    name: &str,
) -> Result<Option<NameAnswer>> {
    let Some(label) = client_name(name) else {
        return Ok(None);
    };

    // A label a zone derives a name from is held by nobody, whoever
    // asked for it and whichever of this network's zones it would be
    // published under. `ns.<suffix>` is the host the apex NS names, so
    // a projection answering there is a resolver that follows the
    // delegation arriving somewhere that is not the daemon -- and on a
    // network that accepts client names, the name is asked for in an
    // unauthenticated DHCPv4 packet carrying option 12.
    //
    // Refused here, where the precedence is, and not in the front-end
    // that derives the name. A projected name is answered forwards and
    // backwards out of this one function, so a front-end that held the
    // name back on the forward path would still have handed it out as
    // the reverse of the client's address -- the two answers
    // disagreeing about who holds a name, which is the thing this
    // file exists to make impossible.
    //
    // Not refused where the name is *written*, for the reason the
    // whole precedence is applied at a read: a lease's host name
    // arrives in a packet and cannot be answered with an error, and a
    // binding's would be an operator refused a label that is a label.
    // Reserving it at the read is reversible and reserves it in every
    // zone the network goes on to publish, including the ones written
    // after the binding.
    //
    // `hostmaster` is reserved on the same rule, and the harm there is
    // smaller: nothing resolves the mail box an SOA names, so what a
    // projection at it costs is mail to the zone's mail box reaching a
    // client. One rule for the names a zone derives is worth more than
    // an exception sized to today's consequence.
    if is_derived_label(&label) {
        return Ok(None);
    }

    // An operator's own record, looked for under each of this
    // network's zones, because a record is stored under its whole
    // owner name and a client sends a label. A label held by a record
    // in *any* of the network's zones is a label a client may not
    // have: the alternative -- taken in the zones where no record
    // holds it, not in the one where a record does -- would make a
    // client's name mean different things in two zones of one
    // network, and an operator who wrote the name down would not have
    // taken it.
    let mut records = Vec::new();
    for zone in zones(conn, reading)? {
        records.extend(static_records_named(
            conn,
            reading,
            &format!("{label}.{}", zone.suffix),
        )?);
    }
    // Any record and not only an address record, which is the whole
    // of what widening the type column changed here. A label an
    // operator wrote an alias or a text record at is a label the
    // operator has taken, so a client asking for it is not told it has
    // it -- where a test for addresses alone would have handed the
    // label to the client and left the operator's own record
    // unanswered.
    if let (held, Some(cursor)) = records_of(&records) {
        return Ok(Some(NameAnswer {
            network: reading.network.to_owned(),
            name: label,
            origin: NameOrigin::StaticRecord,
            records: held,
            cursor,
        }));
    }

    // A binding's hostname. More than one binding may carry it --
    // two selectors for one machine is the ordinary reason, and two
    // machines an operator named alike is the other -- and both are
    // answered with, because they were both written on purpose and
    // choosing between them would be choosing by row order.
    //
    // The comparison is lowered in the statement because a binding's
    // hostname is stored as the operator typed it, and confirmed
    // against the grammar in Rust so that this read and the front-end
    // agree about what a label is. The two cannot disagree on a value
    // that could match: every name the grammar accepts is ASCII.
    let mut statement = conn
        .prepare_cached(
            "SELECT hostname, address, network, cursor_seq FROM binding
             WHERE network = ?1 AND hostname IS NOT NULL AND lower(hostname) = ?2
             ORDER BY address",
        )
        .map_err(storage("preparing a read of the bindings holding a name"))?;
    let rows = statement
        .query_map(params![reading.network, label], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        })
        .map_err(storage("reading the bindings holding a name"))?;

    // One address record per binding that carries the name. An
    // address is the whole of what a projection can say about a name,
    // which is why there is no alias or text record here and no way
    // for a binding to produce one.
    let mut held = Vec::new();
    let mut furthest: Option<Cursor> = None;
    for row in rows {
        let (hostname, address, network, cursor_seq) =
            row.map_err(storage("reading a binding holding a name"))?;
        if client_name(&hostname).as_deref() != Some(label.as_str()) {
            continue;
        }
        let address = address_from_row(address)?;
        reading.guard(&network, BINDING, || address.to_string())?;
        let cursor = Cursor::from_row(reading.epoch, cursor_seq)?;
        if furthest
            .as_ref()
            .is_none_or(|held| held.sequence() < cursor.sequence())
        {
            furthest = Some(cursor);
        }
        held.push(RecordData::A(address));
    }
    if let Some(cursor) = furthest {
        return Ok(Some(NameAnswer {
            network: reading.network.to_owned(),
            name: label,
            origin: NameOrigin::Binding,
            records: held,
            cursor,
        }));
    }

    // And last, a client's own name, where the network accepts one.
    // The switch is read here rather than only where the name is
    // written, so that turning it off stops the names already stored
    // being answered with -- which is what an operator who turns it
    // off is asking for, and it costs nothing because the question is
    // asked at a position in the store's order rather than remembered.
    let network = network(conn, reading.epoch, reading.network)?;
    if !network.is_some_and(|network| network.accept_client_names) {
        return Ok(None);
    }

    lease::name_holder(conn, reading, now, &label)
}

/// What this network answers for the owner name `name`, if anything.
///
/// The forward probe: one name, the records it answers with, and
/// which of the three sources they came from, so that a caller
/// building a reply can give a record from a lease a different
/// lifetime from one an operator configured without asking a second
/// question.
///
/// A name that is not in one of this network's zones is nothing held,
/// and so is a name that is not a name. Both come back the same way,
/// because a query name is chosen by whoever sent the packet.
pub(crate) fn published_name(
    conn: &Connection,
    reading: &Reading<'_>,
    now: i64,
    name: &str,
) -> Result<Option<NameAnswer>> {
    let Some(name) = dns_name_read(name) else {
        return Ok(None);
    };

    // A record an operator wrote is asked for by its whole name,
    // which is how it is stored, and it answers whatever shape the
    // name is: a record may be deeper in a zone than one label.
    let records = static_records_named(conn, reading, &name)?;
    if let (held, Some(cursor)) = records_of(&records) {
        return Ok(Some(NameAnswer {
            network: reading.network.to_owned(),
            name,
            origin: NameOrigin::StaticRecord,
            records: held,
            cursor,
        }));
    }

    // Everything else is one label inside one of this network's
    // zones, because that is the only shape a binding's or a client's
    // name has: the name is a label and the suffix is appended on the
    // way out. The split is at the first dot, so a network holding
    // both `lan` and `guest.lan` answers `host.guest.lan` from the
    // deeper zone without the zones having to be compared.
    let Some((label, suffix)) = name.split_once('.') else {
        return Ok(None);
    };
    if zone(conn, reading, suffix)?.is_none() {
        return Ok(None);
    }

    match client_name_holder(conn, reading, now, label)? {
        // The label is held by a record an operator wrote into
        // another of this network's zones. The record answers under
        // its own name, and nothing answers here: the operator has
        // taken the label, so a binding's or a lease's claim on it
        // loses everywhere rather than in one zone only.
        Some(holder) if holder.origin == NameOrigin::StaticRecord => Ok(None),
        Some(holder) => Ok(Some(NameAnswer { name, ..holder })),
        None => Ok(None),
    }
}

/// What this network answers for the address `address`, if anything.
///
/// The reverse probe, and it is [`published_name`] asked from the other
/// side rather than a second rule. A reverse query holds an address and
/// wants the name; the three sources of a name are reached by address
/// here, and each name they offer is then put to the forward probe and
/// kept only if the forward answer carries this address back. So there
/// is one precedence in this file and not two, and the property a
/// reverse answer most needs is structural: the name a PTR gives out is
/// a name whose own A record is this address, at this instant, because
/// that is the question that was asked to produce it. A reverse rule
/// written separately could answer with a name that the forward rule
/// gives to somebody else -- which is a client told that an address
/// belongs to a machine it does not, in a protocol whose answers people
/// put in access-control lists.
///
/// This is why the measured behaviour of the reference implementation
/// is worth reading forwards: "forward and reverse are the same fact
/// from two sides" (`dns-reverse-from-a-lease-and-a-record`). The
/// [`NameAnswer`] that comes back is the forward answer, so a caller
/// gets the origin with it and a reverse record derived from a lease
/// takes the same lifetime as the forward one without asking a second
/// question.
///
/// Where more than one name answers with the address, the order the
/// candidates are tried in decides, and it is the precedence order: an
/// operator's record first, then a binding's host name, then a client's
/// own. Within one source the order is the store's -- by name for
/// records, by the name a binding carries for bindings -- so that two
/// rows cannot answer differently on two reads.
pub(crate) fn published_address(
    conn: &Connection,
    reading: &Reading<'_>,
    now: i64,
    address: Ipv4Addr,
) -> Result<Option<NameAnswer>> {
    for candidate in reverse_candidates(conn, reading, now, address)? {
        // The forward probe is what decides, including whether this
        // candidate is published at all: a binding's host name that an
        // operator's record has taken answers nothing here, because
        // asking forward for it answers nothing there.
        if let Some(answer) = published_name(conn, reading, now, &candidate)?
            && answer.addresses().contains(&address)
        {
            return Ok(Some(answer));
        }
    }

    Ok(None)
}

/// The owner names that might answer for an address, in precedence
/// order.
///
/// Candidates and not answers: each is a name something in this network
/// holds the address under, and whether the network *publishes* it is
/// [`published_name`]'s question rather than this one's.
///
/// A record is stored under its whole owner name, so it offers that
/// name directly. A binding and a lease hold one label, and the zone's
/// suffix is appended by whatever publishes it -- so each label is
/// offered under every zone the network publishes, most specific first,
/// which is the order a query name is routed to a zone in. A network
/// publishing both `lan` and `guest.lan` answers a label under both,
/// and the reverse of the address therefore has two true answers; the
/// deeper one is given, deterministically, because an answer that
/// depended on row order would differ between two reads of one store.
fn reverse_candidates(
    conn: &Connection,
    reading: &Reading<'_>,
    now: i64,
    address: Ipv4Addr,
) -> Result<Vec<String>> {
    let mut candidates: Vec<String> = static_records_for_address(conn, reading, address)?
        .into_iter()
        .map(|record| record.name)
        .collect();

    let zones = zones(conn, reading)?;
    let mut labels = binding_names_at(conn, reading, address)?;
    labels.extend(lease::name_at_address(conn, reading, now, address)?);

    for label in labels {
        for zone in &zones {
            candidates.push(format!("{label}.{}", zone.suffix));
        }
    }

    Ok(candidates)
}

/// The statement [`binding_names_at`] runs, named so that a test can
/// ask the engine for its plan.
///
/// An index is not a thing a test can check by reading a schema: the
/// index exists either way, and what matters is whether the engine
/// chooses it for this statement. So the text lives here, one copy, and
/// the test that asserts the plan names this index runs the statement
/// the datapath runs rather than a retyped approximation of it.
pub(crate) const BINDING_NAMES_AT: &str = "SELECT hostname, network FROM binding
     WHERE network = ?1 AND address = ?2 AND hostname IS NOT NULL
     ORDER BY hostname, selector_kind, selector_value";

/// The host names the bindings on `address` carry, in name order.
///
/// The read the index in `0012_reverse_names.sql` exists for, and the
/// one read of this table its primary key cannot serve: the key is the
/// selector, and a reverse query has the address. Two bindings may share
/// an address -- two selectors for one machine, named once -- so this is
/// a list, and a binding with no host name offers nothing.
fn binding_names_at(
    conn: &Connection,
    reading: &Reading<'_>,
    address: Ipv4Addr,
) -> Result<Vec<String>> {
    let mut statement = conn.prepare_cached(BINDING_NAMES_AT).map_err(storage(
        "preparing a read of the names a binding's address has",
    ))?;

    let rows = statement
        .query_map(params![reading.network, u32::from(address)], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .map_err(storage("reading the names a binding's address has"))?;

    let mut names = Vec::new();
    for row in rows {
        let (hostname, network) = row.map_err(storage("reading a binding's name"))?;
        reading.guard(&network, BINDING, || address.to_string())?;

        // Canonicalised rather than taken as typed, because a host name
        // is stored as the operator wrote it and the forward probe
        // compares a canonical label. A name that is not a label at all
        // offers no candidate: the operator can write one, and nothing
        // publishes it.
        if let Some(label) = client_name(&hostname) {
            names.push(label);
        }
    }

    Ok(names)
}

/// Every resolver one network forwards to, lowest address first.
///
/// An empty list is the configuration that does not forward, and it is
/// a complete answer rather than a failure: a network that is
/// authoritative for its own names and nothing else needs no switch,
/// just no rows here.
pub(crate) fn upstream_resolvers(
    conn: &Connection,
    reading: &Reading<'_>,
) -> Result<Vec<UpstreamResolver>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT address, network, cursor_seq, written_by FROM upstream_resolver
             WHERE network = ?1 ORDER BY address",
        )
        .map_err(storage(
            "preparing a read of a network's upstream resolvers",
        ))?;

    let rows = statement
        .query_map(params![reading.network], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, String>(3)?,
            ))
        })
        .map_err(storage("reading a network's upstream resolvers"))?;

    let mut resolvers = Vec::new();
    for row in rows {
        let (address, network, cursor_seq, written_by) =
            row.map_err(storage("reading an upstream resolver"))?;
        let address = address_from_row(address)?;
        reading.guard(&network, UPSTREAM_RESOLVER, || resolver_id(address))?;
        resolvers.push(UpstreamResolver {
            network,
            address,
            cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
            written_by,
        });
    }

    Ok(resolvers)
}

/// One of a network's upstream resolvers, or nothing.
pub(crate) fn upstream_resolver(
    conn: &Connection,
    reading: &Reading<'_>,
    address: Ipv4Addr,
) -> Result<Option<UpstreamResolver>> {
    let found: Option<(String, i64, String)> = conn
        .query_row(
            "SELECT network, cursor_seq, written_by FROM upstream_resolver
             WHERE network = ?1 AND address = ?2",
            params![reading.network, u32::from(address)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(storage("reading an upstream resolver"))?;

    match found {
        Some((network, cursor_seq, written_by)) => {
            reading.guard(&network, UPSTREAM_RESOLVER, || resolver_id(address))?;

            Ok(Some(UpstreamResolver {
                network,
                address,
                cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
                written_by,
            }))
        }
        None => Ok(None),
    }
}

/// Every option value one network configures, lowest code first.
///
/// An empty list is the configuration that answers every option from
/// the interface it arrived on, and it is a complete answer rather
/// than a failure: the topology this daemon was built for derives the
/// right value for the two codes that have one, and a network that
/// agrees with its interface needs no rows here.
///
/// The code order is the one the key already holds and costs nothing
/// to ask for. It is not the order the options reach the wire in --
/// that is the front-end's, measured rather than chosen -- so an
/// ordering column here would be a fact about somebody's packet
/// stated in the wrong place.
pub(crate) fn dhcp_options(conn: &Connection, reading: &Reading<'_>) -> Result<Vec<DhcpOption>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT code, value, network, cursor_seq, written_by FROM dhcp_option
             WHERE network = ?1 ORDER BY code",
        )
        .map_err(storage("preparing a read of a network's DHCP options"))?;

    let rows = statement
        .query_map(params![reading.network], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(storage("reading a network's DHCP options"))?;

    let mut options = Vec::new();
    for row in rows {
        let (code, value, network, cursor_seq, written_by) =
            row.map_err(storage("reading a DHCP option"))?;
        let code = DhcpOptionCode::from_stored(code)?;
        reading.guard(&network, DHCP_OPTION, || dhcp_option_id(code))?;
        options.push(DhcpOption {
            network,
            code,
            value: DhcpOptionValue::from_row(code, &value)?,
            cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
            written_by,
        });
    }

    Ok(options)
}

/// What one network answers for one option code, or nothing.
///
/// Serves two callers: the compare-and-set inside a write, and the
/// read handle's own single-option read, which exists because an
/// operator changing one code reads that code back first.
pub(crate) fn dhcp_option(
    conn: &Connection,
    reading: &Reading<'_>,
    code: DhcpOptionCode,
) -> Result<Option<DhcpOption>> {
    let found: Option<(String, String, i64, String)> = conn
        .query_row(
            "SELECT value, network, cursor_seq, written_by FROM dhcp_option
             WHERE network = ?1 AND code = ?2",
            params![reading.network, code.number()],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()
        .map_err(storage("reading a DHCP option"))?;

    match found {
        Some((value, network, cursor_seq, written_by)) => {
            reading.guard(&network, DHCP_OPTION, || dhcp_option_id(code))?;

            Ok(Some(DhcpOption {
                network,
                code,
                value: DhcpOptionValue::from_row(code, &value)?,
                cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
                written_by,
            }))
        }
        None => Ok(None),
    }
}

/// Every name one network forwards, by name and then by address.
///
/// An empty list is the configuration where every name inside the
/// network's zones is answered out of the zone, which is the default
/// and needs no flag: the absence of these rows *is* the absence of
/// the exception.
///
/// The order is the key's and costs nothing to ask for. It is not a
/// precedence: which row covers a query is decided by how long the
/// matching name is, so a caller reading this list in order and
/// stopping at the first hit would have matched a shallower row than
/// the operator configured. The front-end that routes by it says so
/// where it does the matching.
pub(crate) fn forward_names(conn: &Connection, reading: &Reading<'_>) -> Result<Vec<ForwardName>> {
    let mut statement = conn
        .prepare_cached(
            "SELECT name, address, network, cursor_seq, written_by FROM forward_name
             WHERE network = ?1 ORDER BY name, address",
        )
        .map_err(storage("preparing a read of a network's forwarded names"))?;

    let rows = statement
        .query_map(params![reading.network], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
            ))
        })
        .map_err(storage("reading a network's forwarded names"))?;

    let mut forwarded = Vec::new();
    for row in rows {
        let (name, address, network, cursor_seq, written_by) =
            row.map_err(storage("reading a forwarded name"))?;
        let address = address_from_row(address)?;
        reading.guard(&network, FORWARD_NAME, || forward_name_id(&name, address))?;
        forwarded.push(ForwardName {
            network,
            name,
            address,
            cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
            written_by,
        });
    }

    Ok(forwarded)
}

/// One forwarded name of one network, or nothing.
///
/// Both halves of the identity are parameters because both are in the
/// key: one name sent to two resolvers is two rows, so naming the
/// name alone would name a set. What a *front-end* asks of this table
/// is still the whole collection; this serves the compare-and-set
/// inside a removal and the read handle's own single-row read, which
/// is where the position a removal is made against comes from.
pub(crate) fn forward_name(
    conn: &Connection,
    reading: &Reading<'_>,
    name: &str,
    address: Ipv4Addr,
) -> Result<Option<ForwardName>> {
    // The read's grammar and not the write's, which is the asymmetry
    // [`static_record`] has and for the same reason: a caller asking
    // whether this store holds a row is asking a question a name no
    // row could carry answers with "no". The two write paths keep
    // [`canonical_record_name`], where an operator is standing to be
    // told what is wrong with what they typed.
    let Some(name) = dns_name_read(name) else {
        return Ok(None);
    };

    let found: Option<(String, i64, String)> = conn
        .query_row(
            "SELECT network, cursor_seq, written_by FROM forward_name
             WHERE network = ?1 AND name = ?2 AND address = ?3",
            params![reading.network, name, u32::from(address)],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()
        .map_err(storage("reading a forwarded name"))?;

    match found {
        Some((network, cursor_seq, written_by)) => {
            reading.guard(&network, FORWARD_NAME, || forward_name_id(&name, address))?;

            Ok(Some(ForwardName {
                network,
                name,
                address,
                cursor: Cursor::from_row(reading.epoch, cursor_seq)?,
                written_by,
            }))
        }
        None => Ok(None),
    }
}

// ---------------------------------------------------------------------
// The event log.
//
// One function per kind, because the post-state an event carries is
// built by the engine's own JSON function from the same parameters the
// row is written from. Building the JSON in SQL rather than in Rust
// means the escaping is the engine's: a network called `say "hi"` is
// then a correctly quoted event rather than a payload that parses as
// something else.
//
// Each state carries `written_by` last, spelled as the resource row
// spells it, because the snapshot in `history.rs` builds the same
// state from the row and the two are compared against each other. A
// key added to one of the two and not the other, or added in a
// different place, is a consumer holding two descriptions of one
// resource.
// ---------------------------------------------------------------------

/// Append the event for a network that now stands like this, and
/// return the sequence it was given.
///
/// One function for the create and the change, because an event
/// carries the whole post-state of a resource rather than a delta: the
/// two writes leave the same state and so emit the same event, and a
/// second function for the second write would be the place the two
/// spellings diverged.
fn event_network_written(
    transaction: &Transaction<'_>,
    writing: &Writing<'_>,
    name: &str,
    lease_seconds: i64,
    accept_client_names: bool,
    now: i64,
) -> Result<i64> {
    transaction
        .execute(
            // `json(iif(...))` rather than the parameter itself,
            // because the column holds a boolean as 0 or 1 and a
            // consumer parses this state into a typed structure: a 0
            // where it expects a boolean is an event it refuses. The
            // two are the same fact and not the same value, and this
            // is the one place in the store that has to say which.
            "INSERT INTO event_log (network, kind, resource_id, state, recorded_at, actor)
             VALUES (?1, ?2, ?1,
                     json_object('name', ?1, 'lease_seconds', ?4,
                                 'accept_client_names',
                                 json(iif(?5, 'true', 'false')),
                                 'written_by', ?6), ?3, ?6)",
            params![
                name,
                EventKind::Network.as_str(),
                now,
                lease_seconds,
                accept_client_names,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("recording the state a network was left in"))?;

    history::appended(transaction, writing.retention, now)
}

/// Append the event for an attachment that now exists.
fn event_attachment_written(
    transaction: &Transaction<'_>,
    writing: &Writing<'_>,
    network: &str,
    namespace: &str,
    ifname: &str,
    now: i64,
) -> Result<i64> {
    transaction
        .execute(
            "INSERT INTO event_log (network, kind, resource_id, state, recorded_at, actor)
             VALUES (?1, ?2, ?3,
                     json_object('network', ?1, 'namespace', ?4, 'ifname', ?5,
                                 'written_by', ?7), ?6, ?7)",
            params![
                network,
                EventKind::Attachment.as_str(),
                attachment_id(namespace, ifname),
                namespace,
                ifname,
                now,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("recording that an interface was claimed"))?;

    history::appended(transaction, writing.retention, now)
}

/// Append the event for a range that now exists with these ends.
///
/// The addresses go into the state as the integers the row holds
/// rather than as dotted quads. The state is the post-state of the
/// row, and rendering an address for something to read is the job of
/// whatever is doing the reading.
fn event_range_written(
    transaction: &Transaction<'_>,
    writing: &Writing<'_>,
    network: &str,
    name: &str,
    first: Ipv4Addr,
    last: Ipv4Addr,
    now: i64,
) -> Result<i64> {
    transaction
        .execute(
            "INSERT INTO event_log (network, kind, resource_id, state, recorded_at, actor)
             VALUES (?1, ?2, ?3,
                     json_object('network', ?1, 'name', ?3, 'first', ?4, 'last', ?5,
                                 'written_by', ?7), ?6, ?7)",
            params![
                network,
                EventKind::AddressRange.as_str(),
                name,
                u32::from(first),
                u32::from(last),
                now,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("recording an address range"))?;

    history::appended(transaction, writing.retention, now)
}

/// Append the event for a binding that now exists in this form.
///
/// The selector appears twice in the payload: once as the resource's
/// identity, in `resource_id`, and once split into its two parts in
/// the state. A consumer applying events needs the identity to know
/// which resource moved, and needs the parts to avoid parsing that
/// identity back apart.
fn event_binding_written(
    transaction: &Transaction<'_>,
    writing: &Writing<'_>,
    network: &str,
    selector: &Selector,
    address: Ipv4Addr,
    hostname: Option<&str>,
    now: i64,
) -> Result<i64> {
    transaction
        .execute(
            "INSERT INTO event_log (network, kind, resource_id, state, recorded_at, actor)
             VALUES (?1, ?2, ?3,
                     json_object('network', ?1, 'selector_kind', ?4,
                                 'selector_value', ?5, 'address', ?6,
                                 'hostname', ?7, 'written_by', ?9), ?8, ?9)",
            params![
                network,
                EventKind::Binding.as_str(),
                binding_id(selector),
                selector.kind().as_str(),
                selector.value(),
                u32::from(address),
                hostname,
                now,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("recording a binding"))?;

    history::appended(transaction, writing.retention, now)
}

/// Append the event for a zone that now stands like this.
///
/// One function for the create and the change, as a network's is, an
/// event carrying the whole post-state of a resource rather than a
/// delta.
fn event_zone_written(
    transaction: &Transaction<'_>,
    writing: &Writing<'_>,
    network: &str,
    suffix: &str,
    ttl_seconds: i64,
    now: i64,
) -> Result<i64> {
    transaction
        .execute(
            "INSERT INTO event_log (network, kind, resource_id, state, recorded_at, actor)
             VALUES (?1, ?2, ?3,
                     json_object('network', ?1, 'suffix', ?3, 'ttl_seconds', ?4,
                                 'written_by', ?6), ?5, ?6)",
            params![
                network,
                EventKind::Zone.as_str(),
                suffix,
                ttl_seconds,
                now,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("recording the state a zone was left in"))?;

    history::appended(transaction, writing.retention, now)
}

/// Append the event for a static record that now exists.
///
/// The record's data appears twice in the payload, once inside the
/// identity and once as the two columns it is stored as, for the same
/// reason a binding's selector does: a consumer applying events needs
/// the identity to know which resource moved and the parts to avoid
/// parsing that identity back apart.
fn event_static_record_written(
    transaction: &Transaction<'_>,
    writing: &Writing<'_>,
    network: &str,
    name: &str,
    data: &RecordData,
    now: i64,
) -> Result<i64> {
    transaction
        .execute(
            "INSERT INTO event_log (network, kind, resource_id, state, recorded_at, actor)
             VALUES (?1, ?2, ?3,
                     json_object('network', ?1, 'name', ?4, 'type', ?5, 'rdata', ?6,
                                 'written_by', ?8), ?7, ?8)",
            params![
                network,
                EventKind::StaticRecord.as_str(),
                static_record_id(name, data),
                name,
                data.record_type().as_str(),
                data.rdata(),
                now,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("recording a static record"))?;

    history::appended(transaction, writing.retention, now)
}

/// Append the event for a resolver a network now forwards to.
///
/// The address goes into the state as the integer the row holds
/// rather than as a dotted quad, as a range's ends do: the state is
/// the post-state of the row, and rendering an address for something
/// to read belongs to whatever is doing the reading.
fn event_upstream_resolver_written(
    transaction: &Transaction<'_>,
    writing: &Writing<'_>,
    network: &str,
    address: Ipv4Addr,
    now: i64,
) -> Result<i64> {
    transaction
        .execute(
            "INSERT INTO event_log (network, kind, resource_id, state, recorded_at, actor)
             VALUES (?1, ?2, ?3,
                     json_object('network', ?1, 'address', ?4, 'written_by', ?6), ?5, ?6)",
            params![
                network,
                EventKind::UpstreamResolver.as_str(),
                resolver_id(address),
                u32::from(address),
                now,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("recording an upstream resolver"))?;

    history::appended(transaction, writing.retention, now)
}

/// Append the event for an option value a network now answers with.
///
/// The code goes into the state as the number the row holds, as a
/// resolver's address goes in as an integer: the state is the
/// post-state of the row, and the name beside the number is for a
/// person reading a refusal rather than for a consumer applying an
/// event. The value goes in as the canonical text, which is both what
/// the column holds and the one rendering of it there is.
fn event_dhcp_option_written(
    transaction: &Transaction<'_>,
    writing: &Writing<'_>,
    network: &str,
    code: DhcpOptionCode,
    value: &str,
    now: i64,
) -> Result<i64> {
    transaction
        .execute(
            "INSERT INTO event_log (network, kind, resource_id, state, recorded_at, actor)
             VALUES (?1, ?2, ?3,
                     json_object('network', ?1, 'code', ?4, 'value', ?5,
                                 'written_by', ?7), ?6, ?7)",
            params![
                network,
                EventKind::DhcpOption.as_str(),
                dhcp_option_id(code),
                code.number(),
                value,
                now,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("recording a DHCP option"))?;

    history::appended(transaction, writing.retention, now)
}

/// Append the event for a name a network now forwards.
///
/// The address goes into the state as the integer the row holds,
/// exactly as a resolver's does, because the state is the post-state
/// of the row and rendering an address for something to read belongs
/// to whatever is doing the reading.
fn event_forward_name_written(
    transaction: &Transaction<'_>,
    writing: &Writing<'_>,
    network: &str,
    name: &str,
    address: Ipv4Addr,
    now: i64,
) -> Result<i64> {
    transaction
        .execute(
            "INSERT INTO event_log (network, kind, resource_id, state, recorded_at, actor)
             VALUES (?1, ?2, ?3,
                     json_object('network', ?1, 'name', ?4, 'address', ?5,
                                 'written_by', ?7), ?6, ?7)",
            params![
                network,
                EventKind::ForwardName.as_str(),
                forward_name_id(name, address),
                name,
                u32::from(address),
                now,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("recording a forwarded name"))?;

    history::appended(transaction, writing.retention, now)
}

/// Append the event for a resource that no longer exists.
///
/// A deletion is a NULL state rather than a kind of its own: the
/// state an event carries is the resource's whole post-state, and the
/// post-state of something deleted is its absence. A consumer
/// applying events therefore needs no second rule, and applying one
/// twice does no harm.
pub(crate) fn event_deleted(
    transaction: &Transaction<'_>,
    writing: &Writing<'_>,
    network: &str,
    kind: EventKind,
    resource_id: &str,
    now: i64,
) -> Result<i64> {
    transaction
        .execute(
            "INSERT INTO event_log (network, kind, resource_id, state, recorded_at, actor)
             VALUES (?1, ?2, ?3, NULL, ?4, ?5)",
            params![
                network,
                kind.as_str(),
                resource_id,
                now,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("recording that a resource was removed"))?;

    history::appended(transaction, writing.retention, now)
}

// ---------------------------------------------------------------------
// Writes.
// ---------------------------------------------------------------------

/// What every write needs besides the connection it runs on.
///
/// A struct rather than two more parameters on each function, which
/// is not only a matter of length: the clock and the epoch are the
/// same two values for every write the store will ever do, and a
/// signature that repeats them invites a call site to pass a
/// different clock to one write than to the next.
pub(crate) struct Writing<'a> {
    /// The clock every row and event written here is stamped with.
    pub(crate) clock: &'a dyn Clock,
    /// Who the write is recorded against, stamped on the event and
    /// on the row in the same statements that write them. A
    /// parameter of the write rather than state of the store,
    /// because one store serves every connection.
    pub(crate) actor: &'a Actor,
    /// The epoch the cursor this write is assigned belongs to.
    pub(crate) epoch: &'a Epoch,
    /// The guard the reads a write does on its way pass through. A
    /// compare-and-set reads the resource it is about to change, and
    /// that read is scoped like any other.
    pub(crate) guard: &'a CrossNetworkGuard,
    /// How much history the event this write appends is allowed to
    /// leave behind it. Carried with the write rather than consulted
    /// elsewhere because the truncation happens in the write's own
    /// transaction.
    pub(crate) retention: &'a Retention,
}

impl<'a> Writing<'a> {
    /// The scope for a read this write makes inside `network`.
    pub(crate) fn reading<'b>(&'b self, network: &'b str) -> Reading<'b> {
        Reading {
            epoch: self.epoch,
            network,
            guard: self.guard,
        }
    }
}

/// Refuse early if the network named does not exist.
///
/// The foreign keys on the child tables would refuse the write
/// anyway, which is the structural guarantee and stays. This runs
/// first so that the caller is told which network was wrong rather
/// than being handed a constraint violation that names a column.
pub(crate) fn require_network(transaction: &Transaction<'_>, network: &str) -> Result<()> {
    let exists: Option<i64> = transaction
        .query_row(
            "SELECT 1 FROM network WHERE name = ?1",
            params![network],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage("checking that a network exists"))?;

    if exists.is_none() {
        return Err(Error::UnknownNetwork {
            network: network.to_owned(),
        });
    }

    Ok(())
}

/// Create a network, refusing a name already in use.
pub(crate) fn create_network(
    conn: &mut Connection,
    writing: &Writing<'_>,
    name: &str,
) -> Result<Cursor> {
    validate_name("network name", name)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to create a network"))?;

    // The row goes in before its event, which is the other way round
    // from every other write here, and the lease time is why. An event
    // carries the resource's whole post-state, and the lease time in
    // that state is the schema's default rather than anything this
    // call was given -- so the only honest way to name it is to let
    // the database apply it and say what it applied. The alternative
    // is a copy of the number in this file, which is a second place it
    // could be changed and a second thing to keep in step with the
    // migration that gives it to every network written before the
    // column existed.
    //
    // The position is stamped on afterwards for the ordinary reason:
    // it is the event's own sequence, and the event cannot be appended
    // until there is a state for it to describe. Both statements are
    // in one transaction, so the row with no position in it is a state
    // nothing outside this function can read.
    let (lease_seconds, accept_client_names): (i64, bool) = transaction
        .query_row(
            "INSERT INTO network (name, cursor_seq, written_by) VALUES (?1, 0, ?2)
             RETURNING lease_seconds, accept_client_names",
            params![name, writing.actor.as_recorded()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .map_err(|error| {
            if is_constraint(&error) {
                Error::Conflict {
                    kind: NETWORK,
                    id: name.to_owned(),
                    held_by: "a network of that name already exists".to_owned(),
                }
            } else {
                Error::storage("creating a network", error)
            }
        })?;

    let sequence = event_network_written(
        &transaction,
        writing,
        name,
        lease_seconds,
        accept_client_names,
        now,
    )?;

    transaction
        .execute(
            "UPDATE network SET cursor_seq = ?2 WHERE name = ?1",
            params![name, sequence],
        )
        .map_err(storage(
            "recording where a new network sits in the store's order",
        ))?;

    transaction
        .commit()
        .map_err(storage("committing a new network"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Set what a network configures -- how long it holds an address for,
/// and whether it accepts the name a client asks for -- if it is
/// still where the caller read it.
///
/// Both values together rather than one call each, because they are
/// the network's whole configuration and an event carries a
/// resource's whole post-state: a second operation would be a second
/// event describing the same resource from a different direction, and
/// a caller would have to make two writes to configure one network
/// and could get half-way through.
pub(crate) fn update_network(
    conn: &mut Connection,
    writing: &Writing<'_>,
    name: &str,
    expected: &Cursor,
    lease_seconds: i64,
    accept_client_names: bool,
) -> Result<Cursor> {
    validate_lease_seconds(lease_seconds)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to configure a network"))?;

    let current =
        network(&transaction, writing.epoch, name)?.ok_or_else(|| Error::UnknownNetwork {
            network: name.to_owned(),
        })?;
    if &current.cursor != expected {
        return Err(Error::changed(NETWORK, name, expected, &current.cursor));
    }

    let sequence = event_network_written(
        &transaction,
        writing,
        name,
        lease_seconds,
        accept_client_names,
        now,
    )?;

    transaction
        .execute(
            "UPDATE network
                SET lease_seconds = ?2, accept_client_names = ?3, cursor_seq = ?4,
                    written_by = ?5
              WHERE name = ?1",
            params![
                name,
                lease_seconds,
                accept_client_names,
                sequence,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("configuring a network"))?;

    transaction
        .commit()
        .map_err(storage("committing a network's configuration"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Remove a network that is still where the caller read it.
pub(crate) fn delete_network(
    conn: &mut Connection,
    writing: &Writing<'_>,
    name: &str,
    expected: &Cursor,
) -> Result<Cursor> {
    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to remove a network"))?;

    let current =
        network(&transaction, writing.epoch, name)?.ok_or_else(|| Error::UnknownNetwork {
            network: name.to_owned(),
        })?;
    if &current.cursor != expected {
        return Err(Error::changed(NETWORK, name, expected, &current.cursor));
    }

    // The foreign keys are what refuse a network with children, and
    // they refuse it as a constraint violation naming neither the
    // network nor what is still in it. Counting first turns that into
    // a sentence an operator can act on, and the constraint stays
    // underneath as the thing that actually holds.
    let children = count_children(&transaction, name)?;
    if children > 0 {
        return Err(Error::Conflict {
            kind: NETWORK,
            id: name.to_owned(),
            held_by: format!(
                "it still has {children} attachment(s), range(s), binding(s) and lease(s); \
                 remove those first"
            ),
        });
    }

    let sequence = event_deleted(&transaction, writing, name, EventKind::Network, name, now)?;

    transaction
        .execute("DELETE FROM network WHERE name = ?1", params![name])
        .map_err(|error| {
            if is_constraint(&error) {
                Error::Conflict {
                    kind: NETWORK,
                    id: name.to_owned(),
                    held_by: "something in it still refers to it".to_owned(),
                }
            } else {
                Error::storage("removing a network", error)
            }
        })?;

    transaction
        .commit()
        .map_err(storage("committing the removal of a network"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// How many child rows a network still has.
fn count_children(transaction: &Transaction<'_>, network: &str) -> Result<i64> {
    transaction
        .query_row(
            "SELECT (SELECT count(*) FROM attachment WHERE network = ?1)
                  + (SELECT count(*) FROM address_range WHERE network = ?1)
                  + (SELECT count(*) FROM binding WHERE network = ?1)
                  + (SELECT count(*) FROM lease WHERE network = ?1)",
            params![network],
            |row| row.get(0),
        )
        .map_err(storage("counting what a network still holds"))
}

/// Claim an interface for a network, refusing a claim another network
/// already holds.
pub(crate) fn attach_interface(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    namespace: &str,
    ifname: &str,
) -> Result<Cursor> {
    validate_name_part("namespace", namespace)?;
    validate_name_part("interface name", ifname)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to claim an interface"))?;

    require_network(&transaction, network)?;

    let sequence =
        event_attachment_written(&transaction, writing, network, namespace, ifname, now)?;

    let claimed = transaction.execute(
        "INSERT INTO attachment (namespace, ifname, network, cursor_seq, written_by)
         VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            namespace,
            ifname,
            network,
            sequence,
            writing.actor.as_recorded()
        ],
    );

    if let Err(error) = claimed {
        if !is_constraint(&error) {
            return Err(Error::storage("claiming an interface", error));
        }

        // The database refused it. Ask the database which network
        // holds it, so that the refusal names the conflicting party
        // rather than only the fact of the conflict. A constraint
        // violation rolls back the statement and not the transaction,
        // so this read still works; the transaction is then dropped
        // without a commit, which takes the event with it.
        let holder = interface_owner(&transaction, writing.epoch, namespace, ifname)?;

        return Err(match holder {
            Some(attachment) => Error::Conflict {
                kind: ATTACHMENT,
                id: attachment_id(namespace, ifname),
                held_by: format!(
                    "the network {} already holds that interface, and an interface belongs to \
                     exactly one network",
                    attachment.network
                ),
            },
            // Nothing holds it and the insert was still refused, so
            // the constraint that fired was not the one this path is
            // about. Reported as what it is rather than guessed at.
            None => Error::storage("claiming an interface", error),
        });
    }

    transaction
        .commit()
        .map_err(storage("committing a claim on an interface"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Release a network's claim on an interface.
pub(crate) fn detach_interface(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    namespace: &str,
    ifname: &str,
    expected: &Cursor,
) -> Result<Cursor> {
    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to release an interface"))?;

    let id = attachment_id(namespace, ifname);

    // Scoped to the network that asked. An interface another network
    // holds is not found here, rather than being released on that
    // network's behalf.
    let current = attachment(&transaction, &writing.reading(network), namespace, ifname)?
        .ok_or_else(|| Error::NotFound {
            kind: ATTACHMENT,
            id: format!("{id} in the network {network}"),
        })?;
    if &current.cursor != expected {
        return Err(Error::changed(ATTACHMENT, id, expected, &current.cursor));
    }

    let sequence = event_deleted(
        &transaction,
        writing,
        network,
        EventKind::Attachment,
        &id,
        now,
    )?;

    transaction
        .execute(
            "DELETE FROM attachment WHERE namespace = ?1 AND ifname = ?2 AND network = ?3",
            params![namespace, ifname, network],
        )
        .map_err(storage("releasing an interface"))?;

    transaction
        .commit()
        .map_err(storage("committing the release of an interface"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Refuse a span that is not a span, and one that overlaps another of
/// the same network's ranges.
///
/// The overlap check names the network in its statement, which is the
/// whole of the per-network behaviour: two networks may own identical
/// ranges, and routinely do, because they are different address
/// spaces that happen to be written the same way. Two ranges in *one*
/// network that both contain an address make "the lowest free address
/// in this network" a question with two answers, so that is refused.
fn check_span(
    transaction: &Transaction<'_>,
    network: &str,
    name: &str,
    first: Ipv4Addr,
    last: Ipv4Addr,
) -> Result<()> {
    if u32::from(first) > u32::from(last) {
        return Err(Error::Invalid {
            what: "address range",
            detail: format!("{first} is above {last}, so the span runs backwards"),
        });
    }

    let overlapping: Option<String> = transaction
        .query_row(
            "SELECT name FROM address_range
             WHERE network = ?1 AND name <> ?2
               AND first_address <= ?3 AND last_address >= ?4
             ORDER BY first_address LIMIT 1",
            params![network, name, u32::from(last), u32::from(first)],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage("looking for an overlapping range"))?;

    if let Some(other) = overlapping {
        return Err(Error::Conflict {
            kind: RANGE,
            id: name.to_owned(),
            held_by: format!(
                "the range {other} in the same network already covers part of {first}-{last}"
            ),
        });
    }

    Ok(())
}

/// Give a network a range.
pub(crate) fn create_address_range(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    name: &str,
    first: Ipv4Addr,
    last: Ipv4Addr,
) -> Result<Cursor> {
    validate_name("address range name", name)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to create a range"))?;

    require_network(&transaction, network)?;
    check_span(&transaction, network, name, first, last)?;

    let sequence = event_range_written(&transaction, writing, network, name, first, last, now)?;

    transaction
        .execute(
            "INSERT INTO address_range
                 (network, name, first_address, last_address, cursor_seq, written_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                network,
                name,
                u32::from(first),
                u32::from(last),
                sequence,
                writing.actor.as_recorded()
            ],
        )
        .map_err(|error| {
            if is_constraint(&error) {
                Error::Conflict {
                    kind: RANGE,
                    id: name.to_owned(),
                    held_by: format!("the network {network} already has a range called {name}"),
                }
            } else {
                Error::storage("creating an address range", error)
            }
        })?;

    transaction
        .commit()
        .map_err(storage("committing a new address range"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Move the ends of a range that is still where the caller read it.
pub(crate) fn update_address_range(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    name: &str,
    expected: &Cursor,
    first: Ipv4Addr,
    last: Ipv4Addr,
) -> Result<Cursor> {
    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to resize a range"))?;

    let current =
        address_range(&transaction, &writing.reading(network), name)?.ok_or_else(|| {
            Error::NotFound {
                kind: RANGE,
                id: format!("{name} in the network {network}"),
            }
        })?;
    if &current.cursor != expected {
        return Err(Error::changed(RANGE, name, expected, &current.cursor));
    }

    check_span(&transaction, network, name, first, last)?;

    let sequence = event_range_written(&transaction, writing, network, name, first, last, now)?;

    transaction
        .execute(
            "UPDATE address_range
                SET first_address = ?3, last_address = ?4, cursor_seq = ?5, written_by = ?6
              WHERE network = ?1 AND name = ?2",
            params![
                network,
                name,
                u32::from(first),
                u32::from(last),
                sequence,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("resizing an address range"))?;

    transaction
        .commit()
        .map_err(storage("committing a resized address range"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Remove a range that is still where the caller read it.
pub(crate) fn delete_address_range(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    name: &str,
    expected: &Cursor,
) -> Result<Cursor> {
    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to remove a range"))?;

    let current =
        address_range(&transaction, &writing.reading(network), name)?.ok_or_else(|| {
            Error::NotFound {
                kind: RANGE,
                id: format!("{name} in the network {network}"),
            }
        })?;
    if &current.cursor != expected {
        return Err(Error::changed(RANGE, name, expected, &current.cursor));
    }

    let sequence = event_deleted(
        &transaction,
        writing,
        network,
        EventKind::AddressRange,
        name,
        now,
    )?;

    transaction
        .execute(
            "DELETE FROM address_range WHERE network = ?1 AND name = ?2",
            params![network, name],
        )
        .map_err(storage("removing an address range"))?;

    transaction
        .commit()
        .map_err(storage("committing the removal of an address range"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Refuse a hostname this network could not publish.
///
/// The host name's own grammar, which is the same grammar the name a
/// client asks for goes through: one label, letters, digits and
/// hyphens, inside the lengths the wire format can carry. **This was
/// three rules weaker, and the comment that stood here said the
/// stricter grammar "belongs with the zones that publish it rather
/// than here, where refusing a name on a rule the DNS side has not
/// been written yet would be guessing at it."** That was right when
/// the DNS side had no rule to borrow. It now has two, and the
/// consequence of leaving this weak was a silent one: a binding whose
/// hostname was `kettle_1` or `me.lan` was accepted, stored, and then
/// skipped by the read that publishes it -- a name an operator
/// configured, that no query is ever answered from, and that nothing
/// anywhere said a word about.
///
/// So it is refused here, where an operator is standing, and the rule
/// it is refused on is the host name's rather than the record name's:
/// a binding's hostname is published as that host's own name, which is
/// what RFC 1123 section 2.1 restricts. The value is still stored as
/// the operator typed it -- the lowering happens on the read, which is
/// where a binding's hostname has always been compared -- so this
/// refuses a name without changing what a binding holds.
fn validate_hostname(hostname: Option<&str>) -> Result<()> {
    match hostname {
        Some(hostname) => canonical_client_name("hostname", hostname).map(|_| ()),
        None => Ok(()),
    }
}

/// Insert the binding row, turning the key conflict into a refusal
/// that says what to do about it.
///
/// Shared by the two creates, so that the operation which also
/// revokes a lease cannot drift from the one which refuses to.
fn insert_binding(
    transaction: &Transaction<'_>,
    writing: &Writing<'_>,
    network: &str,
    selector: &Selector,
    address: Ipv4Addr,
    hostname: Option<&str>,
    sequence: i64,
) -> Result<()> {
    transaction
        .execute(
            "INSERT INTO binding
                 (network, selector_kind, selector_value, address, hostname, cursor_seq,
                  written_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                network,
                selector.kind().as_str(),
                selector.value(),
                u32::from(address),
                hostname,
                sequence,
                writing.actor.as_recorded()
            ],
        )
        .map_err(|error| {
            if is_constraint(&error) {
                Error::Conflict {
                    kind: BINDING,
                    id: binding_id(selector),
                    held_by: format!(
                        "the network {network} already has a binding for that selector; change \
                         it rather than adding a second answer for one client"
                    ),
                }
            } else {
                Error::storage("configuring a binding", error)
            }
        })?;

    Ok(())
}

/// Configure a binding, refusing a selector the network already has
/// one for.
///
/// The address is refused if a lease holds it, which is the first of
/// the two compare-and-set operations the specification names --
/// "create this binding only if no lease holds the address" -- made a
/// property of this write rather than a second method beside it.
pub(crate) fn create_binding(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    selector: &Selector,
    address: Ipv4Addr,
    hostname: Option<&str>,
) -> Result<Cursor> {
    validate_hostname(hostname)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to configure a binding"))?;

    require_network(&transaction, network)?;
    lease::require_address_unleased(&transaction, writing, network, selector, address)?;

    let sequence = event_binding_written(
        &transaction,
        writing,
        network,
        selector,
        address,
        hostname,
        now,
    )?;

    insert_binding(
        &transaction,
        writing,
        network,
        selector,
        address,
        hostname,
        sequence,
    )?;

    transaction
        .commit()
        .map_err(storage("committing a binding"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Configure a binding and revoke the lease standing in its way, as
/// one operation.
///
/// This is the second compare-and-set operation the specification
/// names, and the only thing that makes it one operation rather than
/// two is that both writes are in the transaction below. A refused
/// binding rolls the revocation back with it, so there is no state in
/// which an address was taken from a client and the binding that
/// justified taking it was not written -- and no window in which
/// something else could be given the address in between.
///
/// `holder` is the lease id, which is what the plain create's refusal
/// told the caller about. The reasoning for the id rather than the
/// position of the lease's last write is in
/// [`crate::lease::revoke_for_binding`].
///
/// Two events are appended, the revocation and then the binding, so
/// the position this returns is the later of the two and a consumer
/// resuming from it has both.
///
/// There is deliberately no matching form of the *change* operation.
/// A binding moved onto a leased address is refused, and the caller's
/// recourse is to revoke the lease and then change the binding, which
/// is two operations with a window between them. That gap is left
/// open rather than filled in advance: the specification names the
/// create, the consumer this store is built for asserts bindings
/// rather than editing them, and the day something needs the other
/// form it is these same two statements in one transaction.
pub(crate) fn create_binding_revoking_lease(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    selector: &Selector,
    address: Ipv4Addr,
    hostname: Option<&str>,
    holder: &Cursor,
) -> Result<Cursor> {
    validate_hostname(hostname)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn.transaction().map_err(storage(
        "starting a transaction to configure a binding over a lease",
    ))?;

    require_network(&transaction, network)?;
    lease::revoke_for_binding(&transaction, writing, network, address, holder)?;

    let sequence = event_binding_written(
        &transaction,
        writing,
        network,
        selector,
        address,
        hostname,
        now,
    )?;

    insert_binding(
        &transaction,
        writing,
        network,
        selector,
        address,
        hostname,
        sequence,
    )?;

    transaction
        .commit()
        .map_err(storage("committing a binding over a revoked lease"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Change a binding that is still where the caller read it.
///
/// The selector is not changeable here, being the binding's identity:
/// a binding whose selector moved is a different binding, and a
/// consumer watching the history would have to be told that one
/// resource went away and another arrived. Removing it and
/// configuring the new one says exactly that.
pub(crate) fn update_binding(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    selector: &Selector,
    expected: &Cursor,
    address: Ipv4Addr,
    hostname: Option<&str>,
) -> Result<Cursor> {
    validate_hostname(hostname)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to change a binding"))?;

    let current = binding(&transaction, &writing.reading(network), selector)?.ok_or_else(|| {
        Error::NotFound {
            kind: BINDING,
            id: format!("{} in the network {network}", binding_id(selector)),
        }
    })?;
    if &current.cursor != expected {
        return Err(Error::changed(
            BINDING,
            binding_id(selector),
            expected,
            &current.cursor,
        ));
    }

    // The same refusal a create gets, and for the same reason: an
    // address a lease holds has one answer already, and a binding
    // arriving at it by a change rather than by a create would be the
    // same two answers reached by a longer route. Note that moving a
    // binding *away* from an address is never refused by this, the
    // check being on where it is going.
    lease::require_address_unleased(&transaction, writing, network, selector, address)?;

    let sequence = event_binding_written(
        &transaction,
        writing,
        network,
        selector,
        address,
        hostname,
        now,
    )?;

    transaction
        .execute(
            "UPDATE binding
                SET address = ?4, hostname = ?5, cursor_seq = ?6, written_by = ?7
              WHERE network = ?1 AND selector_kind = ?2 AND selector_value = ?3",
            params![
                network,
                selector.kind().as_str(),
                selector.value(),
                u32::from(address),
                hostname,
                sequence,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("changing a binding"))?;

    transaction
        .commit()
        .map_err(storage("committing a changed binding"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Remove a binding that is still where the caller read it.
pub(crate) fn delete_binding(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    selector: &Selector,
    expected: &Cursor,
) -> Result<Cursor> {
    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to remove a binding"))?;

    let current = binding(&transaction, &writing.reading(network), selector)?.ok_or_else(|| {
        Error::NotFound {
            kind: BINDING,
            id: format!("{} in the network {network}", binding_id(selector)),
        }
    })?;
    if &current.cursor != expected {
        return Err(Error::changed(
            BINDING,
            binding_id(selector),
            expected,
            &current.cursor,
        ));
    }

    let sequence = event_deleted(
        &transaction,
        writing,
        network,
        EventKind::Binding,
        &binding_id(selector),
        now,
    )?;

    transaction
        .execute(
            "DELETE FROM binding
             WHERE network = ?1 AND selector_kind = ?2 AND selector_value = ?3",
            params![network, selector.kind().as_str(), selector.value()],
        )
        .map_err(storage("removing a binding"))?;

    transaction
        .commit()
        .map_err(storage("committing the removal of a binding"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

// ---------------------------------------------------------------------
// The names a network publishes.
//
// Three resources, and between them two rules that are not expressible
// as constraints on a single row and so are checked in the transaction
// that does the write.
//
// A record has to fall inside one of its network's zones, because a
// record outside every zone is one an operator configured and that no
// query will ever be answered from -- the same "silently never given"
// failure the constrained type column guards against, arriving by a
// different route.
//
// And a zone that still has records inside it refuses to be removed,
// which is the same shape as a network with bindings refusing to be
// deleted. It is here rather than in the schema because a record is
// not a child row of a zone: which zone a record belongs to is derived
// from its name, so there is no foreign key for the database to
// enforce, and the alternative to this check is a record that was
// legal when it was written becoming unanswerable without anything
// saying so.
// ---------------------------------------------------------------------

/// The zone a name belongs to, where the name is the parameter: the
/// network's zone whose suffix the name ends in, most specific first.
///
/// A name is inside a zone if it *is* the suffix -- the zone's apex --
/// or if it ends in a dot and the suffix. The dot is what stops
/// `notprinter.lan` being read as inside the zone `printer.lan`, which
/// a plain "ends with" would accept, and it is why this is not a
/// `LIKE` on its own.
///
/// The **pattern** side of the `LIKE` is built from a stored zone
/// suffix, and that is what makes this safe rather than the parameter:
/// a suffix has been through [`canonical_host_name`], so it holds only
/// letters, digits, hyphens and dots, and `_` and `%` -- the two
/// wildcards -- are impossible in it. The parameter is the value being
/// matched, where a wildcard means nothing, so a record name holding
/// an underscore is matched literally and the relaxation
/// [`canonical_record_name`] allows costs this statement nothing. The
/// two sides being different grammars is the point; swapping them
/// would make `_` in a record name match any character.
const ZONE_FOR_NAME: &str = "SELECT suffix FROM zone
     WHERE network = ?1 AND (?2 = suffix OR ?2 LIKE '%.' || suffix)
     ORDER BY length(suffix) DESC LIMIT 1";

/// A record inside a zone that no deeper zone of this network also
/// covers, where the *zone* is the parameter.
///
/// The outer comparison is the one above with the two sides swapped,
/// because this caller has the zone and wants a record rather than
/// the other way round. The pattern is still built from a suffix, so
/// the reasoning above about which side a wildcard could reach is
/// unchanged -- and it holds for the inner comparison too, whose
/// pattern is another zone's suffix.
///
/// The `NOT EXISTS` is what makes this the right question for a
/// removal. Zones nest, so a record inside `lan` may be inside
/// `guest.lan` as well, and a read reaches the most specific zone
/// covering a name: the row that loses its zone when `lan` goes is
/// only the row no remaining zone covers more closely. Comparing
/// lengths is how "more closely" is decided, and that is sound
/// because both suffixes cover one name and are therefore suffixes of
/// each other -- of two suffixes of one name, the longer is the
/// deeper.
const RECORD_NO_DEEPER_ZONE_COVERS: &str = "SELECT name FROM static_record
     WHERE network = ?1 AND (name = ?2 OR name LIKE '%.' || ?2)
       AND NOT EXISTS (
            SELECT 1 FROM zone
             WHERE zone.network = ?1
               AND length(zone.suffix) > length(?2)
               AND (static_record.name = zone.suffix
                    OR static_record.name LIKE '%.' || zone.suffix))
     ORDER BY name LIMIT 1";

/// The same comparison twice more, with a name from the *record*
/// grammar on the pattern side.
///
/// What makes the two statements above need no escape is that their
/// pattern is always a zone's suffix: that has been through
/// [`canonical_host_name`], so `_` is impossible in it. A forwarded
/// name has been through [`canonical_record_name`] instead, where an
/// underscore is exactly the relaxation that grammar exists for --
/// and `_` is one of `LIKE`'s two wildcards. Unescaped,
/// `_acme-challenge.lan` as a pattern would match
/// `x.Qacme-challenge.lan` as readily as the names beneath the row
/// itself, so the escape is not belt and braces here; it is what
/// makes these two mean what the two above mean.
///
/// `%` stays impossible in either grammar, and `\` is in neither,
/// which is what leaves it free to be the escape character. The value
/// side needs nothing either way: a wildcard means nothing there.
const RECORD_AT_OR_BENEATH_NAME: &str = r"SELECT name FROM static_record
     WHERE network = ?1
       AND (name = ?2 OR name LIKE '%.' || replace(?2, '_', '\_') ESCAPE '\')
     ORDER BY name LIMIT 1";

/// A zone of this network at or beneath a forwarded name, longest
/// first so a refusal names the deepest one in the way.
const ZONE_AT_OR_BENEATH_NAME: &str = r"SELECT suffix FROM zone
     WHERE network = ?1
       AND (suffix = ?2 OR suffix LIKE '%.' || replace(?2, '_', '\_') ESCAPE '\')
     ORDER BY length(suffix) DESC LIMIT 1";

/// The nearest forwarded name of this network covering a name, with
/// one of the resolvers it goes to, where the *covered name* is the
/// parameter.
///
/// Both write paths that can put something inside a forwarded
/// subtree ask this one question of this one statement: a record at
/// the name, and a zone published at it. What makes it one question
/// is that a forwarder is reached before anything shallower and after
/// anything deeper, so "a forwarded name at or above this name" is
/// the whole of what either writer needs to know.
///
/// The pattern is built from the column here rather than from the
/// parameter, and the column holds forwarded names, so it is escaped
/// for the reason above. Longest first, because the row taking the
/// name is the deepest one covering it and that is the row an
/// operator would remove. One row and not the collection: a name sent
/// to two resolvers is two rows and one exception, so the first is
/// enough to say what is in the way.
const FORWARDED_NAME_AT_OR_ABOVE: &str = r"SELECT name, address FROM forward_name
     WHERE network = ?1
       AND (?2 = name OR ?2 LIKE '%.' || replace(name, '_', '\_') ESCAPE '\')
     ORDER BY length(name) DESC LIMIT 1";

/// The types a network already holds records of at one name.
///
/// The question RFC 1034 section 3.6.2 makes the write path ask: an
/// alias may not share a node with any other data. Distinct types
/// rather than rows, because the rule is about what kinds are there
/// and a name legitimately holds several records of one kind.
const RECORD_TYPES_AT_NAME: &str =
    "SELECT DISTINCT type FROM static_record WHERE network = ?1 AND name = ?2 ORDER BY type";

/// Refuse a record that would share a name with an alias, in either
/// direction.
///
/// RFC 1034 section 3.6.2: "If a CNAME RR is present at a node, no
/// other data should be present." The store's key is
/// `(network, name, type, rdata)` and would hold both perfectly
/// happily, so the rule is the write path's to enforce -- and it is
/// enforced in both directions, because an operator writes the two
/// records in whichever order they happen to write them and a rule
/// that held in only one would be a rule that depended on that order.
///
/// A second alias at a name holding one is refused too, by the same
/// sentence read the same way: an alias is other data as far as an
/// existing alias is concerned, two of them at one name would make
/// "the canonical name of this name" two answers, and a chase would
/// have to pick one by row order.
///
/// An alias at a zone's own apex is refused for the same reason and
/// not by the same read. The apex holds the two records nobody wrote
/// -- the derived SOA and the derived NS -- and a handler answers
/// both there while chasing an alias for every other type, so an
/// alias at a suffix is a node holding a CNAME and other data just as
/// surely as one at a name holding an address record. Neither derived
/// record is a row, so the read below cannot see them; the suffix
/// itself is a row, which is what makes this decidable here. An
/// address or a text record at an apex stays legal, the apex being a
/// name like any other for the types an operator can write.
///
/// What this cannot reach is a collision with a *projected* name --
/// one a binding or a lease contributes -- because that is not a row
/// in this table and the set of them changes without anything being
/// written here. The precedence between an operator's record and a
/// projection is therefore where it was already decided, on the read
/// path, and an operator's alias wins there exactly as an operator's
/// address record does.
fn require_no_alias_collision(
    transaction: &Transaction<'_>,
    network: &str,
    name: &str,
    data: &RecordData,
    suffix: &str,
) -> Result<()> {
    let writing_alias = data.record_type() == RecordType::Cname;

    if writing_alias && suffix == name {
        return Err(Error::Conflict {
            kind: STATIC_RECORD,
            id: static_record_id(name, data),
            held_by: format!(
                "the name {name} is the apex of the network {network}'s zone {suffix}, where that \
                 zone's SOA and NS are answered from, and RFC 1034 section 3.6.2 allows no other \
                 data at a name an alias is held at"
            ),
        });
    }

    let mut statement = transaction
        .prepare_cached(RECORD_TYPES_AT_NAME)
        .map_err(storage("preparing a read of the types held at a name"))?;
    let rows = statement
        .query_map(params![network, name], |row| row.get::<_, String>(0))
        .map_err(storage("reading the types held at a name"))?;

    let mut held = Vec::new();
    for row in rows {
        held.push(row.map_err(storage("reading a type held at a name"))?);
    }

    let alias_held = held.iter().any(|kind| kind == RecordType::Cname.as_str());

    let conflict = if writing_alias {
        held.first().map(|kind| {
            format!(
                "the network {network} already holds a record of type {kind} at {name}, and RFC \
                 1034 section 3.6.2 allows no other data at a name an alias is held at"
            )
        })
    } else if alias_held {
        Some(format!(
            "the network {network} already holds a record of type {} at {name}, and RFC 1034 \
             section 3.6.2 allows no other data at a name an alias is held at",
            RecordType::Cname
        ))
    } else {
        None
    };

    if let Some(held_by) = conflict {
        return Err(Error::Conflict {
            kind: STATIC_RECORD,
            id: static_record_id(name, data),
            held_by,
        });
    }

    Ok(())
}

/// The suffix of the zone a record's name falls inside, or a refusal
/// naming the name.
///
/// The suffix is returned rather than discarded because the caller's
/// next question is about it: an alias is refused at a zone's apex,
/// and asking for the suffix twice would be two reads of one row with
/// nothing holding the two answers together.
fn require_zone_for(transaction: &Transaction<'_>, network: &str, name: &str) -> Result<String> {
    let found: Option<String> = transaction
        .query_row(ZONE_FOR_NAME, params![network, name], |row| row.get(0))
        .optional()
        .map_err(storage("looking for the zone a record belongs to"))?;

    let Some(suffix) = found else {
        return Err(Error::Invalid {
            what: "static record",
            detail: format!(
                "the name {name} falls inside none of the network {network}'s zones, so no query \
                 would ever be answered from it; configure the zone first"
            ),
        });
    };

    Ok(suffix)
}

/// Refuse a forwarded name that is not an exception inside one of its
/// network's zones.
///
/// Four refusals. The first two are the two halves of what "an
/// exception carved out of a zone's authority" means. The second two
/// keep the exception from swallowing something already configured at
/// or beneath it, and each is the mirror of a refusal made on that
/// other row's own write path -- which is what stops the same pair of
/// rows being reachable by writing them in the other order.
///
/// A name inside no zone of this network is refused because the
/// question it asks is a different one. This table beats a zone's
/// authority over a name; which resolver a name the network was never
/// authoritative for goes to is `upstream_resolver`'s question, which
/// it answers for the network as a whole and is not being extended to
/// answer per name. The reference implementation was measured
/// accepting such a row and sending that name to the resolver the row
/// names, so this is a narrowing with a reason and not a row that
/// would have done nothing.
///
/// A name that *is* a zone's suffix is refused because it is not an
/// exception at all: it covers the zone entire, and every record an
/// operator configured inside that zone would stop being answered
/// with nothing saying so -- the silent drop this store refuses at
/// every other opportunity. An operator who wants a whole suffix sent
/// upstream wants it not to be a zone.
fn require_forwardable_name(
    transaction: &Transaction<'_>,
    network: &str,
    name: &str,
) -> Result<()> {
    let found: Option<String> = transaction
        .query_row(ZONE_FOR_NAME, params![network, name], |row| row.get(0))
        .optional()
        .map_err(storage("looking for the zone a forwarded name belongs to"))?;

    let Some(suffix) = found else {
        return Err(Error::Invalid {
            what: FORWARD_NAME,
            detail: format!(
                "the name {name} falls inside none of the network {network}'s zones, and this is \
                 how a name is excepted from a zone's own authority rather than how a resolver is \
                 chosen for a name the network never answered for; configure the zone first"
            ),
        });
    };

    if suffix == name {
        return Err(Error::Invalid {
            what: FORWARD_NAME,
            detail: format!(
                "the name {name} is the whole of the network {network}'s zone {suffix}, so \
                 forwarding it would leave every record configured in that zone unanswered; a \
                 suffix that should go upstream entire should not be a zone"
            ),
        });
    }

    // A record at or beneath this name. A catalog keys a handler by
    // name and a read walks labels from the most specific, so a
    // forwarder here is reached before the zone that holds the
    // record and the record stops being answered with nothing saying
    // so -- the same silent drop the refusal above is for, written
    // the other way round.
    //
    // At or beneath, because a forwarder takes the whole subtree
    // under its name and not only the name itself: a record at
    // `a.printer.lan` is as unanswerable behind a forwarder at
    // `printer.lan` as one at `printer.lan` is.
    let inhabited: Option<String> = transaction
        .query_row(RECORD_AT_OR_BENEATH_NAME, params![network, name], |row| {
            row.get(0)
        })
        .optional()
        .map_err(storage(
            "looking for the records a forwarded name would cover",
        ))?;

    if let Some(record) = inhabited {
        return Err(Error::Conflict {
            kind: FORWARD_NAME,
            id: name.to_owned(),
            held_by: format!(
                "the network {network} holds the record {record}, which is at or beneath \
                 {name}, and a name beneath a forwarded name is answered by that name's \
                 resolver rather than from the records configured for it; remove the record \
                 first"
            ),
        });
    }

    // And a zone at or beneath it, which is the same walk reaching
    // the other kind of entry first. A zone deeper than this name
    // takes that subtree back from the forwarder, so the row would go
    // on naming a resolver no query for those names could reach. The
    // refusal above has already dealt with the zone this name sits
    // inside, so what is left here is a zone deeper than it.
    let narrowed: Option<String> = transaction
        .query_row(ZONE_AT_OR_BENEATH_NAME, params![network, name], |row| {
            row.get(0)
        })
        .optional()
        .map_err(storage(
            "looking for the zones a forwarded name would cover",
        ))?;

    if let Some(deeper) = narrowed {
        return Err(Error::Conflict {
            kind: FORWARD_NAME,
            id: name.to_owned(),
            held_by: format!(
                "the network {network} publishes the zone {deeper}, which is at or beneath \
                 {name}, and a zone deeper than a forwarded name is answered from its own \
                 records rather than by that name's resolver; remove the zone first"
            ),
        });
    }

    Ok(())
}

/// An alias one network holds at one name, if it holds one there.
const ALIAS_AT_NAME: &str = "SELECT rdata FROM static_record
     WHERE network = ?1 AND name = ?2 AND type = 'cname' LIMIT 1";

/// The forwarded name covering this name, if this network has one,
/// with the resolver it goes to.
///
/// [`FORWARDED_NAME_AT_OR_ABOVE`] read for its two callers, so that
/// neither repeats the row handling and the question is asked in one
/// place by both.
fn forwarded_name_covering(
    transaction: &Transaction<'_>,
    network: &str,
    name: &str,
) -> Result<Option<(String, Ipv4Addr)>> {
    let found: Option<(String, i64)> = transaction
        .query_row(FORWARDED_NAME_AT_OR_ABOVE, params![network, name], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()
        .map_err(storage("looking for a forwarded name covering a name"))?;

    match found {
        Some((forwarded, address)) => Ok(Some((forwarded, address_from_row(address)?))),
        None => Ok(None),
    }
}

/// Refuse a zone whose suffix is a name this network already holds
/// something at that only works below an apex.
///
/// Two refusals, and both are the mirror of a refusal made on the
/// other row's own write path. Each of those was written to keep a
/// name from becoming unanswerable with nothing saying so, and each
/// asked its question of the zones that existed when the row was
/// written -- so without the mirror the same pair of rows is reachable
/// by writing them in the other order, and the refusal protects
/// nothing.
///
/// A **forwarded name** at or above this suffix is
/// [`require_forwardable_name`]'s second and fourth refusals from the
/// other side. At the suffix, a catalog registers a zone handler and
/// then a forwarder, keyed by name, so the forwarder would replace
/// the handler: every record an operator configured inside the zone
/// would stop being answered and the whole suffix would go to a
/// resolver instead. Above it, the new zone is the deeper entry and
/// it is the forwarded name that stops being reached for that
/// subtree, leaving a row naming a resolver nothing goes to -- which
/// is the renewal an exception exists for, quietly failing for one
/// name.
///
/// Beneath the suffix is the configuration this table is *for* and is
/// not refused. A forwarded name is written inside a zone, so a zone
/// published above an existing exception leaves that exception exactly
/// where it was: still the deepest entry, still reached first, still
/// excepted from the zone it was carved out of.
///
/// An **alias** at this suffix is [`require_no_alias_collision`]'s
/// apex refusal from the other side. The apex answers the SOA and the
/// NS the zone derives, so an alias there is a node holding a CNAME
/// and other data, which RFC 1034 section 3.6.2 forbids.
///
/// Each remedy names the row rather than the zone, because the row is
/// what an operator removes to make the zone serveable.
fn require_suffix_is_free(
    transaction: &Transaction<'_>,
    network: &str,
    suffix: &str,
) -> Result<()> {
    if let Some((name, address)) = forwarded_name_covering(transaction, network, suffix)? {
        return Err(Error::Conflict {
            kind: ZONE,
            id: suffix.to_owned(),
            held_by: format!(
                "the network {network} forwards the name {name} to {address}, which covers \
                 {suffix}, and a zone is reached before any forwarder above it: this zone would \
                 be answered from its own records rather than by that resolver, and that name \
                 would stop being an exception for this subtree; remove the forwarded name first"
            ),
        });
    }

    let alias: Option<String> = transaction
        .query_row(ALIAS_AT_NAME, params![network, suffix], |row| row.get(0))
        .optional()
        .map_err(storage("looking for an alias at a zone's suffix"))?;

    if let Some(target) = alias {
        return Err(Error::Conflict {
            kind: ZONE,
            id: suffix.to_owned(),
            held_by: format!(
                "the network {network} holds an alias at {suffix} standing for {target}, and the \
                 apex of a zone answers that zone's SOA and NS, which RFC 1034 section 3.6.2 \
                 allows no alias to share a name with; remove the alias first"
            ),
        });
    }

    Ok(())
}

/// Refuse a suffix with no room left for the names its own zone
/// derives.
///
/// [`canonical_host_name`] has already held the suffix to what the
/// wire can carry. This is the narrower question the zone asks on top
/// of it: the handler built for this zone derives `hostmaster.` and
/// `ns.` in front of the suffix, and a derived name over
/// [`DNS_NAME_LIMIT`] octets cannot be built at all. See
/// [`DERIVED_NAME_OCTETS`] for why that is refused here rather than
/// discovered later.
///
/// Only on the way in. A suffix an earlier build accepted is left
/// exactly as it is -- this is not consulted by the read path or by
/// [`delete_zone`], so a zone already written over the bound can
/// still be removed, which is the one thing an operator holding one
/// needs to be able to do.
fn require_room_for_derived_names(suffix: &str) -> Result<()> {
    let room = DNS_NAME_LIMIT - DERIVED_NAME_OCTETS;
    let octets = dns_name_octets(suffix);

    if octets > room {
        return Err(Error::Invalid {
            what: "zone suffix",
            detail: format!(
                "the suffix {suffix} is {octets} octets on the wire and a zone's suffix has \
                 {room} to work with, the names a zone derives from its own suffix -- the SOA's \
                 hostmaster and the apex NS -- needing {DERIVED_NAME_OCTETS} more and a name \
                 over {DNS_NAME_LIMIT} being one the wire format cannot carry"
            ),
        });
    }

    Ok(())
}

/// Give a network a zone.
pub(crate) fn create_zone(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    suffix: &str,
    ttl_seconds: i64,
) -> Result<Cursor> {
    let suffix = canonical_host_name("zone suffix", suffix)?;
    require_room_for_derived_names(&suffix)?;
    validate_ttl_seconds(ttl_seconds)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to create a zone"))?;

    require_network(&transaction, network)?;
    require_suffix_is_free(&transaction, network, &suffix)?;

    let sequence = event_zone_written(&transaction, writing, network, &suffix, ttl_seconds, now)?;

    transaction
        .execute(
            "INSERT INTO zone (network, suffix, ttl_seconds, cursor_seq, written_by)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                network,
                suffix,
                ttl_seconds,
                sequence,
                writing.actor.as_recorded()
            ],
        )
        .map_err(|error| {
            if is_constraint(&error) {
                Error::Conflict {
                    kind: ZONE,
                    id: suffix.clone(),
                    held_by: format!(
                        "the network {network} already publishes {suffix}; change that zone \
                         rather than adding a second answer for one suffix"
                    ),
                }
            } else {
                Error::storage("creating a zone", error)
            }
        })?;

    transaction
        .commit()
        .map_err(storage("committing a new zone"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Change how long a zone's records may be cached, where the zone is
/// still where the caller read it.
///
/// The suffix cannot be changed, being the zone's identity: a zone
/// whose suffix moved is a different zone, and a consumer watching the
/// history has to be told that one resource went away and another
/// arrived rather than that one changed shape. It is also the only
/// changeable thing a zone has, which is what makes this the whole of
/// the operation.
pub(crate) fn update_zone(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    suffix: &str,
    expected: &Cursor,
    ttl_seconds: i64,
) -> Result<Cursor> {
    let suffix = canonical_host_name("zone suffix", suffix)?;
    validate_ttl_seconds(ttl_seconds)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to change a zone"))?;

    let current =
        zone(&transaction, &writing.reading(network), &suffix)?.ok_or_else(|| Error::NotFound {
            kind: ZONE,
            id: format!("{suffix} in the network {network}"),
        })?;
    if &current.cursor != expected {
        return Err(Error::changed(ZONE, &suffix, expected, &current.cursor));
    }

    let sequence = event_zone_written(&transaction, writing, network, &suffix, ttl_seconds, now)?;

    transaction
        .execute(
            "UPDATE zone SET ttl_seconds = ?3, cursor_seq = ?4, written_by = ?5
              WHERE network = ?1 AND suffix = ?2",
            params![
                network,
                suffix,
                ttl_seconds,
                sequence,
                writing.actor.as_recorded()
            ],
        )
        .map_err(storage("changing a zone"))?;

    transaction
        .commit()
        .map_err(storage("committing a changed zone"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// A forwarded name inside a zone that no deeper zone of this
/// network also covers, where the *zone* is the parameter:
/// [`RECORD_NO_DEEPER_ZONE_COVERS`]'s question asked of the other
/// table, and everything that comment says applies here unchanged.
const FORWARDED_NAME_NO_DEEPER_ZONE_COVERS: &str = "SELECT name FROM forward_name
     WHERE network = ?1 AND (name = ?2 OR name LIKE '%.' || ?2)
       AND NOT EXISTS (
            SELECT 1 FROM zone
             WHERE zone.network = ?1
               AND length(zone.suffix) > length(?2)
               AND (forward_name.name = zone.suffix
                    OR forward_name.name LIKE '%.' || zone.suffix))
     ORDER BY name LIMIT 1";

/// Remove a zone that is still where the caller read it.
///
/// Refused while a record inside it is still configured, naming one,
/// for the reason this section's comment gives: the record would stay
/// in the store, answer nothing, and say nothing about why. Refused
/// while a *forwarded name* inside it is configured for the same
/// reason read through [`require_forwardable_name`]: that row is how a
/// name is excepted from a zone's authority, and a removal would leave
/// it with nothing to be excepted from -- a row the write path refuses
/// to create, left behind by a removal, still sending one name to a
/// resolver the network chose for a zone it no longer publishes.
///
/// Both questions are asked of the rows this zone is the *closest*
/// zone to, not of every row beneath its suffix. With zones `lan` and
/// `guest.lan`, a row at `x.guest.lan` is answered out of `guest.lan`
/// and removing `lan` leaves it exactly where it was, so refusing on
/// it would be refusing on a row nothing was about to happen to --
/// and an operator with nested zones would have to dismantle the
/// inner one to retire the outer. The queries above decide
/// "closest"; the rule they implement is the read path's, which
/// reaches the most specific zone covering a name.
pub(crate) fn delete_zone(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    suffix: &str,
    expected: &Cursor,
) -> Result<Cursor> {
    let suffix = canonical_host_name("zone suffix", suffix)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to remove a zone"))?;

    let current =
        zone(&transaction, &writing.reading(network), &suffix)?.ok_or_else(|| Error::NotFound {
            kind: ZONE,
            id: format!("{suffix} in the network {network}"),
        })?;
    if &current.cursor != expected {
        return Err(Error::changed(ZONE, &suffix, expected, &current.cursor));
    }

    let inhabited: Option<String> = transaction
        .query_row(
            RECORD_NO_DEEPER_ZONE_COVERS,
            params![network, suffix],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage("looking for the records only this zone covers"))?;

    if let Some(name) = inhabited {
        return Err(Error::Conflict {
            kind: ZONE,
            id: suffix.clone(),
            held_by: format!(
                "the record {name} is inside it, and a record outside every zone answers \
                 nothing; remove the records first"
            ),
        });
    }

    let excepted: Option<String> = transaction
        .query_row(
            FORWARDED_NAME_NO_DEEPER_ZONE_COVERS,
            params![network, suffix],
            |row| row.get(0),
        )
        .optional()
        .map_err(storage(
            "looking for the forwarded names only this zone covers",
        ))?;

    if let Some(name) = excepted {
        return Err(Error::Conflict {
            kind: ZONE,
            id: suffix.clone(),
            held_by: format!(
                "the forwarded name {name} is inside it, and a name excepted from no zone's \
                 authority is a row this store refuses to write; remove the forwarded names \
                 first"
            ),
        });
    }

    let sequence = event_deleted(
        &transaction,
        writing,
        network,
        EventKind::Zone,
        &suffix,
        now,
    )?;

    transaction
        .execute(
            "DELETE FROM zone WHERE network = ?1 AND suffix = ?2",
            params![network, suffix],
        )
        .map_err(storage("removing a zone"))?;

    transaction
        .commit()
        .map_err(storage("committing the removal of a zone"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Refuse a record at or beneath a name this network forwards.
///
/// [`require_forwardable_name`]'s third refusal from the other side,
/// and the reason is the one that side gives: a forwarder is keyed by
/// its own name, a read walks labels from the most specific, so the
/// forwarder is reached before the zone this record would be answered
/// from and the record answers nothing. Without this the same pair is
/// reachable by writing the forwarded name first, which is the order
/// an operator carving an exception out of a zone would naturally
/// write in.
///
/// The row named in the refusal is the deepest forwarded name
/// covering this one, because that is the row actually taking the
/// name and so the row to remove. A record *above* a forwarded name
/// is not this question and is not refused: that name is still
/// answered from its zone, and the forwarder only takes what is
/// beneath it.
fn require_no_forwarded_name_above(
    transaction: &Transaction<'_>,
    network: &str,
    name: &str,
    data: &RecordData,
) -> Result<()> {
    if let Some((forwarded, address)) = forwarded_name_covering(transaction, network, name)? {
        return Err(Error::Conflict {
            kind: STATIC_RECORD,
            id: static_record_id(name, data),
            held_by: format!(
                "the network {network} forwards the name {forwarded} to {address}, which covers \
                 {name}, and a name at or beneath a forwarded name is answered by that name's \
                 resolver rather than from the records configured for it; remove the forwarded \
                 name first"
            ),
        });
    }

    Ok(())
}

/// Write a record into one of a network's zones.
///
/// The create is a compare-and-set against the record not existing,
/// and because the whole of a record is its identity that is the only
/// compare-and-set it has: there is no update operation, so a record
/// this network already holds is refused rather than overwritten with
/// itself.
///
/// The same record in another network is not a conflict and never
/// was. A name means nothing outside a network -- `printer.lan` in two
/// networks is two unrelated machines -- which is the second axis of
/// the property this store exists to get right, and the first one
/// where what collides is a name rather than an address.
pub(crate) fn create_static_record(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    name: &str,
    data: &RecordData,
) -> Result<Cursor> {
    let name = canonical_record_name("record name", name)?;
    let data = &canonical_record_data(data)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to write a static record"))?;

    require_network(&transaction, network)?;
    let suffix = require_zone_for(&transaction, network, &name)?;
    require_no_alias_collision(&transaction, network, &name, data, &suffix)?;
    require_no_forwarded_name_above(&transaction, network, &name, data)?;

    let sequence = event_static_record_written(&transaction, writing, network, &name, data, now)?;

    transaction
        .execute(
            "INSERT INTO static_record
                 (network, name, type, rdata, cursor_seq, written_by)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                network,
                name,
                data.record_type().as_str(),
                data.rdata(),
                sequence,
                writing.actor.as_recorded()
            ],
        )
        .map_err(|error| {
            if is_constraint(&error) {
                Error::Conflict {
                    kind: STATIC_RECORD,
                    id: static_record_id(&name, data),
                    held_by: format!("the network {network} already holds that record"),
                }
            } else {
                Error::storage("writing a static record", error)
            }
        })?;

    transaction
        .commit()
        .map_err(storage("committing a static record"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Remove a static record that is still where the caller read it.
pub(crate) fn delete_static_record(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    name: &str,
    data: &RecordData,
    expected: &Cursor,
) -> Result<Cursor> {
    let name = canonical_record_name("record name", name)?;
    let data = &canonical_record_data(data)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to remove a static record"))?;

    let current =
        static_record(&transaction, &writing.reading(network), &name, data)?.ok_or_else(|| {
            Error::NotFound {
                kind: STATIC_RECORD,
                id: format!("{} in the network {network}", static_record_id(&name, data)),
            }
        })?;
    if &current.cursor != expected {
        return Err(Error::changed(
            STATIC_RECORD,
            static_record_id(&name, data),
            expected,
            &current.cursor,
        ));
    }

    let sequence = event_deleted(
        &transaction,
        writing,
        network,
        EventKind::StaticRecord,
        &static_record_id(&name, data),
        now,
    )?;

    transaction
        .execute(
            "DELETE FROM static_record
             WHERE network = ?1 AND name = ?2 AND type = ?3 AND rdata = ?4",
            params![network, name, data.record_type().as_str(), data.rdata()],
        )
        .map_err(storage("removing a static record"))?;

    transaction
        .commit()
        .map_err(storage("committing the removal of a static record"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Give a network somewhere to forward to.
///
/// The create is a compare-and-set against the resolver not already
/// being configured: an address this network already forwards to is
/// refused rather than written twice, because a resolver listed twice
/// is one a forwarder would consult twice and nothing would say why.
pub(crate) fn create_upstream_resolver(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    address: Ipv4Addr,
) -> Result<Cursor> {
    let now = writing.clock.unix_seconds();
    let transaction = conn.transaction().map_err(storage(
        "starting a transaction to configure an upstream resolver",
    ))?;

    require_network(&transaction, network)?;

    let sequence = event_upstream_resolver_written(&transaction, writing, network, address, now)?;

    transaction
        .execute(
            "INSERT INTO upstream_resolver (network, address, cursor_seq, written_by)
             VALUES (?1, ?2, ?3, ?4)",
            params![
                network,
                u32::from(address),
                sequence,
                writing.actor.as_recorded()
            ],
        )
        .map_err(|error| {
            if is_constraint(&error) {
                Error::Conflict {
                    kind: UPSTREAM_RESOLVER,
                    id: resolver_id(address),
                    held_by: format!("the network {network} already forwards to {address}"),
                }
            } else {
                Error::storage("configuring an upstream resolver", error)
            }
        })?;

    transaction
        .commit()
        .map_err(storage("committing an upstream resolver"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Take a resolver away from a network, where it is still where the
/// caller read it.
///
/// There is no update, for the same reason a static record has none:
/// the whole of this resource is its identity, so a resolver whose
/// address moved is a different resolver. Removing the last one is how
/// a network stops forwarding, and it is not a special case of
/// anything -- the absence of these rows is the configuration that
/// does not forward.
pub(crate) fn delete_upstream_resolver(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    address: Ipv4Addr,
    expected: &Cursor,
) -> Result<Cursor> {
    let now = writing.clock.unix_seconds();
    let transaction = conn.transaction().map_err(storage(
        "starting a transaction to remove an upstream resolver",
    ))?;

    let current =
        upstream_resolver(&transaction, &writing.reading(network), address)?.ok_or_else(|| {
            Error::NotFound {
                kind: UPSTREAM_RESOLVER,
                id: format!("{address} in the network {network}"),
            }
        })?;
    if &current.cursor != expected {
        return Err(Error::changed(
            UPSTREAM_RESOLVER,
            resolver_id(address),
            expected,
            &current.cursor,
        ));
    }

    let sequence = event_deleted(
        &transaction,
        writing,
        network,
        EventKind::UpstreamResolver,
        &resolver_id(address),
        now,
    )?;

    transaction
        .execute(
            "DELETE FROM upstream_resolver WHERE network = ?1 AND address = ?2",
            params![network, u32::from(address)],
        )
        .map_err(storage("removing an upstream resolver"))?;

    transaction
        .commit()
        .map_err(storage("committing the removal of an upstream resolver"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Say what a network answers for one option code.
///
/// One operation for both halves of it, because the resource has one
/// changeable part and a code holds one value: `expected` is what
/// says which half the caller meant. Nothing, and this is a
/// compare-and-set against the code not being configured -- a value
/// already there is a conflict rather than an overwrite, so a caller
/// that had not read the network is told rather than silently
/// replacing somebody's answer. A position, and it is a
/// compare-and-set against the value still being at it, exactly as a
/// zone's TTL is.
///
/// There is no unconditional write of either kind, which is the rule
/// the whole store keeps: a read followed by a write is correct only
/// until something gets in between, and two operators changing one
/// network's resolver list from the same stale read is how a network
/// comes to advertise an answer neither of them chose.
///
/// Changing the value rather than removing a row and writing another
/// is also what keeps the answer continuous: between the two writes
/// of a remove-and-write the network would answer the derived value
/// for a configured code, or nothing at all.
pub(crate) fn set_dhcp_option(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    code: DhcpOptionCode,
    value: &str,
    expected: Option<&Cursor>,
) -> Result<Cursor> {
    let parsed = canonical_dhcp_option_value(code, value)?;
    let value = parsed.rendered();

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to set a DHCP option"))?;

    require_network(&transaction, network)?;

    let current = dhcp_option(&transaction, &writing.reading(network), code)?;
    match (&current, expected) {
        (Some(current), Some(expected)) if &current.cursor != expected => {
            return Err(Error::changed(
                DHCP_OPTION,
                dhcp_option_id(code),
                expected,
                &current.cursor,
            ));
        }
        (Some(current), None) => {
            return Err(Error::Conflict {
                kind: DHCP_OPTION,
                id: dhcp_option_id(code),
                held_by: format!(
                    "the network {network} already answers the DHCP option {code} with {}; \
                     change that value rather than adding a second answer for one code",
                    current.value.rendered()
                ),
            });
        }
        (None, Some(_)) => {
            return Err(Error::NotFound {
                kind: DHCP_OPTION,
                id: format!("{} in the network {network}", dhcp_option_id(code)),
            });
        }
        _ => {}
    }

    let sequence = event_dhcp_option_written(&transaction, writing, network, code, &value, now)?;

    // Two statements rather than an upsert, because the caller has
    // already said which of the two they meant and the engine
    // refusing the other is the last check that they were right.
    let changed = if current.is_some() {
        transaction
            .execute(
                "UPDATE dhcp_option SET value = ?3, cursor_seq = ?4, written_by = ?5
                  WHERE network = ?1 AND code = ?2",
                params![
                    network,
                    code.number(),
                    value,
                    sequence,
                    writing.actor.as_recorded()
                ],
            )
            .map_err(storage("changing a DHCP option"))?
    } else {
        transaction
            .execute(
                "INSERT INTO dhcp_option (network, code, value, cursor_seq, written_by)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    network,
                    code.number(),
                    value,
                    sequence,
                    writing.actor.as_recorded()
                ],
            )
            .map_err(|error| {
                if is_constraint(&error) {
                    Error::Conflict {
                        kind: DHCP_OPTION,
                        id: dhcp_option_id(code),
                        held_by: format!(
                            "the network {network} already answers the DHCP option {code}"
                        ),
                    }
                } else {
                    Error::storage("setting a DHCP option", error)
                }
            })?
    };

    // The statement above matched the row this transaction read, or
    // the database is not the one it was read from. Nothing in this
    // build can produce that, which is why it is an assertion of the
    // transaction's own consistency rather than a case with a
    // remedy.
    if changed != 1 {
        return Err(Error::Malformed {
            detail: format!(
                "setting the DHCP option {code} in the network {network} changed {changed} rows"
            ),
        });
    }

    transaction
        .commit()
        .map_err(storage("committing a DHCP option"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Stop a network answering for one option code, where its value is
/// still where the caller read it.
///
/// Removing the row is how a code goes back to whatever the front-end
/// derives, which for codes 3 and 6 is the arrival interface's own
/// address and for the rest is nothing at all. That is not a special
/// case of anything: the absence of a row is the configuration that
/// does not override, as the absence of an upstream resolver is the
/// configuration that does not forward.
pub(crate) fn delete_dhcp_option(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    code: DhcpOptionCode,
    expected: &Cursor,
) -> Result<Cursor> {
    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to remove a DHCP option"))?;

    let current = dhcp_option(&transaction, &writing.reading(network), code)?.ok_or_else(|| {
        Error::NotFound {
            kind: DHCP_OPTION,
            id: format!("{} in the network {network}", dhcp_option_id(code)),
        }
    })?;
    if &current.cursor != expected {
        return Err(Error::changed(
            DHCP_OPTION,
            dhcp_option_id(code),
            expected,
            &current.cursor,
        ));
    }

    let sequence = event_deleted(
        &transaction,
        writing,
        network,
        EventKind::DhcpOption,
        &dhcp_option_id(code),
        now,
    )?;

    transaction
        .execute(
            "DELETE FROM dhcp_option WHERE network = ?1 AND code = ?2",
            params![network, code.number()],
        )
        .map_err(storage("removing a DHCP option"))?;

    transaction
        .commit()
        .map_err(storage("committing the removal of a DHCP option"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Send one name inside a network's zones to a resolver instead of
/// answering it.
///
/// The create is a compare-and-set against this name not already
/// being sent to this resolver: the same pair twice is refused rather
/// than written twice, as a resolver listed twice is. The same name
/// with a *different* address is a second row and not a conflict,
/// because that is two resolvers for one name, which is what the key
/// says.
///
/// There is no update, for the reason a static record and a resolver
/// have none: the whole of this resource is its identity, so a row
/// whose name or address moved is a different row. Removing the last
/// row of a name is how that name goes back to being answered out of
/// its zone, and that is not a special case of anything -- the
/// absence of these rows is the configuration that forwards nothing.
pub(crate) fn create_forward_name(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    name: &str,
    address: Ipv4Addr,
) -> Result<Cursor> {
    // A record's grammar rather than a host name's, because
    // `_acme-challenge.<zone>` is the shape this table exists for. The
    // canonical form is what goes in the column, so the spelling an
    // operator typed cannot become a second row.
    let name = canonical_record_name(FORWARD_NAME, name)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to forward a name"))?;

    require_network(&transaction, network)?;
    require_forwardable_name(&transaction, network, &name)?;

    let sequence = event_forward_name_written(&transaction, writing, network, &name, address, now)?;

    transaction
        .execute(
            "INSERT INTO forward_name (network, name, address, cursor_seq, written_by)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                network,
                name,
                u32::from(address),
                sequence,
                writing.actor.as_recorded()
            ],
        )
        .map_err(|error| {
            if is_constraint(&error) {
                Error::Conflict {
                    kind: FORWARD_NAME,
                    id: forward_name_id(&name, address),
                    held_by: format!("the network {network} already sends {name} to {address}"),
                }
            } else {
                Error::storage("forwarding a name", error)
            }
        })?;

    transaction
        .commit()
        .map_err(storage("committing a forwarded name"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// Stop sending one name to one resolver, where the row is still
/// where the caller read it.
///
/// Removing the last row of a name gives the name back to the zone,
/// which answers it authoritatively again from the next query -- with
/// nothing swept and no catalog rebuilt by this call. Which handler a
/// name reaches is routing, and the front-end reads that when it
/// builds a catalog, so a name given back to its zone is answered out
/// of the zone once the interface serving it is next built. The same
/// bound the zone list and the resolver list already have, and the
/// front-end says so where it reads them.
pub(crate) fn delete_forward_name(
    conn: &mut Connection,
    writing: &Writing<'_>,
    network: &str,
    name: &str,
    address: Ipv4Addr,
    expected: &Cursor,
) -> Result<Cursor> {
    let name = canonical_record_name(FORWARD_NAME, name)?;

    let now = writing.clock.unix_seconds();
    let transaction = conn
        .transaction()
        .map_err(storage("starting a transaction to stop forwarding a name"))?;

    let current = forward_name(&transaction, &writing.reading(network), &name, address)?
        .ok_or_else(|| Error::NotFound {
            kind: FORWARD_NAME,
            id: format!(
                "{} in the network {network}",
                forward_name_id(&name, address)
            ),
        })?;
    if &current.cursor != expected {
        return Err(Error::changed(
            FORWARD_NAME,
            forward_name_id(&name, address),
            expected,
            &current.cursor,
        ));
    }

    let sequence = event_deleted(
        &transaction,
        writing,
        network,
        EventKind::ForwardName,
        &forward_name_id(&name, address),
        now,
    )?;

    transaction
        .execute(
            "DELETE FROM forward_name WHERE network = ?1 AND name = ?2 AND address = ?3",
            params![network, name, u32::from(address)],
        )
        .map_err(storage("removing a forwarded name"))?;

    transaction
        .commit()
        .map_err(storage("committing the removal of a forwarded name"))?;

    Ok(Cursor::new(
        writing.epoch.clone(),
        sequence_as_position(sequence)?,
    ))
}

/// The position a snapshot reads at.
///
/// The highest sequence number the store has ever issued, as of
/// whatever view the connection has -- read out of the counter the
/// engine keeps for the log's sequence rather than as the largest
/// sequence still in the table. Those differ once old events have
/// been evicted, and it is the counter that is the position: the
/// largest number still present would send a resuming consumer back
/// to before the events that were evicted, which is the one thing a
/// cursor must never do.
///
/// Zero means nothing has been written yet. There is no event at
/// zero, which is what makes it safe to mean "before everything".
pub(crate) fn snapshot_position(conn: &Connection) -> Result<u64> {
    let sequence: i64 = conn
        .query_row(
            "SELECT coalesce((SELECT seq FROM sqlite_sequence WHERE name = 'event_log'), 0)",
            [],
            |row| row.get(0),
        )
        .map_err(storage("reading the store's current position"))?;

    sequence_as_position(sequence)
}

/// Turn a sequence number the engine issued into a position.
pub(crate) fn sequence_as_position(sequence: i64) -> Result<u64> {
    u64::try_from(sequence).map_err(|_| Error::Malformed {
        detail: format!("it issued the sequence number {sequence}, which is not a position"),
    })
}

#[cfg(test)]
mod tests {
    use super::{
        attachment_id, canonical_host_name, canonical_lease_hostname, canonical_record_name,
        client_name, validate_name, validate_name_part,
    };
    use crate::error::Error;

    #[test]
    fn a_name_is_canonicalised_rather_than_taken_as_written() {
        // The three things the grammar does rather than refuses, each
        // because the two spellings are the same name: case, because a
        // DNS name is case-insensitive while a TEXT column is not; the
        // root's trailing dot; and the two together.
        for (written, canonical) in [
            ("lan", "lan"),
            ("LAN", "lan"),
            ("lan.", "lan"),
            ("Printer.LAN.", "printer.lan"),
            ("a-b.c0.lan", "a-b.c0.lan"),
            ("0leading-digit.lan", "0leading-digit.lan"),
        ] {
            assert_eq!(
                canonical_host_name("zone suffix", written).unwrap(),
                canonical,
                "{written}"
            );
        }
    }

    #[test]
    fn a_name_the_wire_format_could_not_carry_is_refused() {
        // A name occupies a length octet per label plus the root's
        // zero, so what the limit bounds is not the length of the text
        // an operator typed. This one is 255 characters -- inside the
        // limit every other name in the store is held to -- and 257
        // octets on the wire, which is the case that makes the
        // arithmetic worth doing rather than counting the text.
        let deep = ["a"; 128].join(".");
        assert_eq!(deep.len(), 255);

        // The length and shape rules are the wire format's, so both
        // validators refuse these and the loop asserts both: a rule
        // that moved into one of them would be a rule the other had
        // quietly lost.
        for refused in [
            "",
            ".",
            "a..b",
            "..",
            &"a".repeat(64),
            &deep,
            "-leading.lan",
            "trailing-.lan",
            "pr\u{00ed}nter.lan",
        ] {
            assert!(
                matches!(
                    canonical_record_name("record name", refused),
                    Err(Error::Invalid { .. })
                ),
                "{refused:?} was accepted as a record name"
            );
            assert!(
                matches!(
                    canonical_host_name("zone suffix", refused),
                    Err(Error::Invalid { .. })
                ),
                "{refused:?} was accepted as a host name"
            );
        }

        // And the boundary is where it says it is: sixty-three octets
        // is a label and sixty-four is not.
        assert!(canonical_record_name("record name", &"a".repeat(63)).is_ok());
    }

    #[test]
    fn an_underscore_is_a_record_names_business_and_not_a_host_names() {
        // The one rule the two validators differ on, asserted from
        // both sides in one test so that a change to either fails
        // here. A record's owner name may hold an underscore in any
        // label -- RFC 2181 section 11, and the reference
        // implementation was measured agreeing -- and a name that will
        // be published as a host's own may not, per RFC 1123 section
        // 2.1.
        for accepted in [
            "_acme-challenge.example",
            "_acme-challenge.host.example",
            "mid._sub.example",
            "_under.example",
        ] {
            assert!(
                canonical_record_name("record name", accepted).is_ok(),
                "{accepted:?} was refused as a record name"
            );
            assert!(
                matches!(
                    canonical_host_name("zone suffix", accepted),
                    Err(Error::Invalid { .. })
                ),
                "{accepted:?} was accepted as a host name"
            );
        }

        // The refusal says which character and whose rule it is,
        // because an operator reading it is deciding whether they
        // wanted a record or a host.
        let refusal = canonical_host_name("zone suffix", "_acme-challenge.example").unwrap_err();
        match refusal {
            Error::Invalid { detail, .. } => {
                assert!(detail.contains('_'), "{detail}");
                assert!(detail.contains("host's name"), "{detail}");
            }
            other => panic!("the refusal was {other:?}"),
        }

        // And a client's own name, which is the read path's half of
        // the same split: one label, and the host name's characters.
        assert_eq!(client_name("kettle"), Some("kettle".to_owned()));
        assert_eq!(client_name("kettle_1"), None);
    }

    #[test]
    fn a_name_with_a_newline_in_it_is_refused() {
        // The name is repeated into an event's payload and into every
        // log line that reports the resource. A newline in the middle
        // of one is how a single event becomes two that both look
        // well-formed.
        let refusal = validate_name("network name", "alpha\nbeta").unwrap_err();

        match refusal {
            Error::Invalid { what, detail } => {
                assert_eq!(what, "network name");
                assert!(detail.contains("control character"), "{detail}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn an_empty_name_is_refused() {
        assert!(matches!(
            validate_name("network name", ""),
            Err(Error::Invalid { .. })
        ));
    }

    #[test]
    fn a_clients_own_name_is_one_label_and_a_dot_is_the_refusal_that_matters() {
        // What a client may call itself, read from the wire. The
        // answer is a canonical label or nothing at all, never an
        // error: the value arrives in an unauthenticated packet.
        for (sent, canonical) in [
            ("kettle", "kettle"),
            ("KeTTle", "kettle"),
            ("lbr1-lbrlab-1795723089", "lbr1-lbrlab-1795723089"),
            ("0leading-digit", "0leading-digit"),
        ] {
            assert_eq!(client_name(sent).as_deref(), Some(canonical), "{sent:?}");
        }

        // The dot is refused rather than stripped or split, and it is
        // the refusal the whole rule exists for: the zone's suffix is
        // appended by whatever publishes the name, so a client that
        // cannot send a dot cannot place itself inside another zone,
        // deeper in its own, or at a zone's apex. Note that `kettle.`
        // is refused here although the grammar an operator's name
        // goes through would strip that dot and accept it -- a client
        // sending a name that is already whole is not sending a label.
        for refused in [
            "",
            "me.lan",
            "kettle.",
            ".kettle",
            "-kettle",
            "kettle-",
            "kettle_two",
            "kettle kettle",
            "w\u{00fc}ste",
            "kettle\u{0000}",
            &"a".repeat(64),
        ] {
            assert_eq!(client_name(refused), None, "{refused:?}");
        }

        // Sixty-three octets is the longest label the wire format can
        // describe, and the bound is the format's rather than this
        // store's.
        assert_eq!(
            client_name(&"a".repeat(63)).as_deref(),
            Some(&*"a".repeat(63))
        );
    }

    #[test]
    fn a_clients_name_written_through_the_store_is_refused_rather_than_dropped() {
        // The other half of the asymmetry. A front-end drops a name
        // the grammar above refuses, which is what keeps an error path
        // out of a stranger's reach; a consumer writing a lease
        // through the store gets a sentence saying what was wrong with
        // the value it sent.
        assert_eq!(canonical_lease_hostname(None).unwrap(), None);
        assert_eq!(
            canonical_lease_hostname(Some("KeTTle")).unwrap().as_deref(),
            Some("kettle")
        );

        let refusal = canonical_lease_hostname(Some("me.lan")).unwrap_err();
        match refusal {
            Error::Invalid { what, detail } => {
                assert_eq!(what, "client name");
                assert!(detail.contains("one label"), "{detail}");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    #[test]
    fn the_halves_of_an_interface_identity_may_not_contain_its_separator() {
        // Without this, `a/b` in namespace `x` and `b` in namespace
        // `x/a` would report the same identity in the event log, and
        // a consumer applying both would hold one resource where
        // there are two.
        assert_eq!(attachment_id("x/a", "b"), attachment_id("x", "a/b"));

        assert!(matches!(
            validate_name_part("namespace", "x/a"),
            Err(Error::Invalid { .. })
        ));
        assert!(matches!(
            validate_name_part("interface name", "a/b"),
            Err(Error::Invalid { .. })
        ));
    }
}
