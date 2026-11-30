//! What goes back, and the bytes it becomes.
//!
//! The option set an answer carries is measured rather than chosen:
//! it is what a client that asked for nothing was observed to receive,
//! which is nine options -- message type, server identifier, lease
//! time, renewal and rebinding times, subnet mask, broadcast address,
//! router and nameserver -- in that order, with the router and the
//! nameserver defaulting to the server's own address.
//!
//! Every one of them comes from the only honest source. The message
//! type is the answer being built. The server identifier, the router
//! and the nameserver are the address of the interface the request
//! arrived on. The mask and the broadcast address are that address
//! and the prefix configured beside it. The lease time is the
//! network's, and the renewal and rebinding times are a half and
//! seven-eighths of it, which are the measured fractions.
//!
//! Reading an interface's address and prefix is observation, not
//! per-network state: nothing is remembered between packets. Which is
//! why [`ServerFacts`] is a parameter of every answer rather than
//! something this layer holds.
//!
//! An answer that describes a configuration carries a tenth option
//! where the network publishes exactly one zone: option 15, that
//! zone's suffix, immediately after option 6. That position is
//! measured rather than chosen, and so is the fact that it makes the
//! nine ten (`dns-domain-name-option-position`). A network publishing
//! none has no suffix to send, and one publishing several would be
//! answering out of whichever row came back first -- so both carry no
//! option 15, which is a refusal to choose rather than a choice. The
//! decision itself is not made here; this layer is handed the name or
//! nothing.
//!
//! An acknowledgement carries a further option where the client asked
//! to be called something and the network let it have the name:
//! option 12, its own name back, last of the lot. That is where and
//! when the reference implementation was measured putting it -- in
//! the acknowledgement and not in the offer
//! (`dhcp-ack-echoes-the-clients-host-name`), and after option 15
//! where both are present (`dns-domain-name-option-position`) -- and
//! the one difference is which clients get it. It is echoed only where the
//! name was the client's to have, because telling a client it holds a
//! name that an operator's record or another client's lease holds is
//! telling it something untrue.
//!
//! # The values an operator configures, and where they go
//!
//! Seven codes can carry a configured value, and two of them -- the
//! router and the nameserver -- already have a derived one. A
//! configured value replaces that derivation where the derived option
//! already sits, so an answer carrying a configured router is the
//! same answer with different octets in it. The other five have no
//! derived value and nowhere measured to be, so they are written
//! after option 15 and before the client's name, lowest code first.
//!
//! **That last order is chosen rather than measured, and the
//! difference is worth a paragraph.** The reference implementation
//! emits a configured option in the reverse of the order it appeared
//! on its own command line, and configuring the router and the
//! nameserver moves option 15 from tenth to eighth with the two
//! configured values after it (`dhcp-configured-option-order`,
//! `dhcp-configured-router-and-resolver-position`). An order that is
//! a function of how somebody's configuration file happened to be
//! written is not a protocol fact and is not something this layer
//! could read off: these values arrive from a table keyed by network
//! and code, which has no configuration order to reverse. RFC 2131
//! specifies no order at all, and a client reads an options area by
//! code rather than by position.
//!
//! So the derived options stay exactly where they were measured --
//! option 15 tenth (`dns-domain-name-option-position`), the client's
//! name last -- and the configured codes beyond them go in ascending
//! code order, which is the order the table's own key already yields
//! and needs no second rule to state. The differential rig compares
//! each option's bytes and declares the order of a configured answer
//! a divergence.
//!
//! # What is deliberately not here
//!
//! An MTU, a boot server, or any code outside the seven. The table a
//! configured value comes from constrains the code to those, and the
//! next one arrives in the same change as the encoder that serves it,
//! so a value an operator configured and no client was ever given
//! cannot exist.
//!
//! Nothing bounds the *total*, and a reader should not mistake that
//! for a decision taken here. An answer is sent whole: RFC 1542
//! section 2.1's three hundred octets are a floor, and the two
//! hundred and fifty-five octets the store refuses above are a bound
//! on one option's value rather than on their sum. So a network
//! configuring seven options at that bound is answered with some two
//! kilobytes of datagram, where RFC 2131 section 2 obliges a client
//! to be prepared for five hundred and seventy-six -- option 57 being
//! how a client says it can take more, which this layer is neither
//! told nor reads. No configuration this front-end exists to serve
//! comes near it: a household's whole option set costs fifty-nine
//! octets of the datagram.

use std::net::Ipv4Addr;

use crate::wire::error::{Error, Result};
use crate::wire::request::Request;
use crate::wire::{
    BOOT_REPLY, CHADDR_BYTES, FILE_BYTES, FIXED_BYTES, MAGIC_COOKIE, OPTION_END, SNAME_BYTES,
};

/// Option 53, the message type.
const OPTION_MESSAGE_TYPE: u8 = 53;
/// Option 54, the server identifier.
const OPTION_SERVER_IDENTIFIER: u8 = 54;
/// Option 51, how long the address is held for.
const OPTION_LEASE_TIME: u8 = 51;
/// Option 58, when the client should start renewing.
const OPTION_RENEWAL_TIME: u8 = 58;
/// Option 59, when the client should start looking for another server.
const OPTION_REBINDING_TIME: u8 = 59;
/// Option 1, the subnet mask.
const OPTION_SUBNET_MASK: u8 = 1;
/// Option 28, the broadcast address.
const OPTION_BROADCAST_ADDRESS: u8 = 28;
/// Option 3, the router.
const OPTION_ROUTER: u8 = 3;
/// Option 6, the nameserver.
const OPTION_DOMAIN_NAME_SERVER: u8 = 6;
/// The two codes this layer has a value for whether or not one is
/// configured, and therefore the two whose place in the option order
/// is measured rather than chosen.
///
/// A configured value for one of these replaces the derived value
/// where the derived option already sits. Every other configured code
/// is written after option 15, in code order, because it has no
/// measured place of its own to keep.
const DERIVED_CODES: [u8; 2] = [OPTION_ROUTER, OPTION_DOMAIN_NAME_SERVER];
/// Option 15, the domain name a client appends to its own.
const OPTION_DOMAIN_NAME: u8 = 15;
/// Option 12, the client's own host name, echoed back.
const OPTION_HOST_NAME: u8 = 12;

/// The most octets a client's name may occupy in an answer.
///
/// One DNS label, so RFC 1035 section 2.3.4's sixty-three. The
/// grammar that produces the name already holds it to that -- it is
/// `teneral_store::client_name` and it is the only thing in this
/// project that decides what a client may call itself -- and this is
/// the width the option's own length byte can describe, which is a
/// different claim about the same number and is this layer's to make.
const LONGEST_CLIENT_NAME: usize = 63;

/// The bits an IPv4 address has, which is the longest prefix there is.
const ADDRESS_BITS: u8 = 32;

/// The most octets a domain name may occupy in an answer, which is
/// what the option's own length byte can describe. The store holds a
/// suffix shorter than this, a name on the wire being at most 253
/// octets, so nothing configurable reaches it.
const LONGEST_DOMAIN_NAME: usize = 255;

/// The most octets an option's value may occupy, which is what the
/// option's own length byte can describe.
///
/// RFC 2132's length field is one octet, so this is the whole of what
/// one instance of a code can carry. The store refuses a configured
/// value longer than this measured without compression, which is an
/// upper bound on what the encoders below write; this is the same
/// number stated where the field's width is known, and it is why
/// nothing here has a length to get wrong.
const LONGEST_OPTION_VALUE: usize = 255;

/// The most octets of a message compression pointer's offset, which
/// is what its fourteen bits can describe.
///
/// RFC 1035 section 4.1.4 spends the top two bits of a pointer saying
/// that it is one, so an offset past this cannot be pointed at and
/// the name is written out instead. Nothing configurable reaches it:
/// an option's value stops at 255 octets.
const LONGEST_POINTER_OFFSET: usize = 0x3fff;

/// The top two bits of a message compression pointer, which are what
/// say it is one rather than a label length.
const POINTER_MARK: u16 = 0xc000;

/// The most octets one label of a domain name may occupy, from RFC
/// 1035 section 2.3.4.
///
/// A longer one cannot be written at all: the octet that introduces a
/// label spends its top two bits on saying it is not a pointer. The
/// store refuses one, so this is the bound being stated where the
/// shape of the field is known.
const LONGEST_LABEL: usize = 63;

/// The octets a BOOTP message is padded out to.
///
/// RFC 1542 section 2.1 lists the consistency checks a BOOTP entity
/// SHOULD perform on arrival, the first of which is that the IP total
/// length and the UDP length be large enough to hold "the minimal
/// BOOTP header of 300 octets (in the UDP data field)" -- and then
/// says that a message failing a check MUST be silently discarded. So
/// a reply shorter than this is one a conforming receiver is told to
/// drop without a word, and a server that does not pad is relying on
/// its clients not having implemented the check. The same section's
/// NOTE requires a receiver to accept a *longer* message, which is why
/// the padding is a floor and never a limit.
const BOOTP_MINIMUM_BYTES: usize = 300;

/// Which answer this is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnswerKind {
    /// What a DISCOVER is answered with: here is an address, and this
    /// is what you would get with it.
    Offer,
    /// What a REQUEST or an INFORM is answered with.
    Acknowledgement,
    /// A refusal: the address the client asked for is not one it may
    /// have here. A client that receives one starts again from
    /// DISCOVER.
    Refusal,
}

impl AnswerKind {
    /// The option 53 value RFC 2131 gives this answer.
    fn code(self) -> u8 {
        match self {
            AnswerKind::Offer => 2,
            AnswerKind::Acknowledgement => 5,
            AnswerKind::Refusal => 6,
        }
    }
}

/// What the interface a request arrived on says about this server.
///
/// Four of the nine options come out of this and nothing else, which
/// is the point of gathering it into one value: an answer built from
/// an interface's address and an unrelated prefix would be an answer
/// nobody could reconstruct afterwards. Two of the four -- the router
/// and the nameserver -- are a default a network can configure over,
/// which is [`NetworkFacts`]; the other two are the mask and the
/// broadcast address, which no configured value may contradict
/// because the kernel holds the truth about them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ServerFacts {
    address: Ipv4Addr,
    prefix_length: u8,
}

impl ServerFacts {
    /// The address and prefix an interface was observed to hold.
    ///
    /// A prefix longer than an address has bits is refused rather than
    /// clamped. The value comes from the kernel, so it being wrong is
    /// a fault somewhere above this layer -- and a mask computed from
    /// a clamped prefix would be wrong rather than absent, which a
    /// client would then carry for the life of its lease.
    pub fn new(address: Ipv4Addr, prefix_length: u8) -> Result<Self> {
        if prefix_length > ADDRESS_BITS {
            return Err(Error::PrefixTooLong { prefix_length });
        }
        Ok(ServerFacts {
            address,
            prefix_length,
        })
    }

    /// The interface's address, which is the server identifier
    /// always, and the router and the nameserver by default.
    ///
    /// The derivation is the right answer wherever the gateway and
    /// the resolver are this machine, which is the topology this
    /// front-end was built for and where configuring them per network
    /// would be a row per network restating what the interface says.
    /// It is simply false on a network whose router, resolver and
    /// DHCP server are three different hosts, and [`NetworkFacts`] is
    /// where such a network says so: a configured value for either
    /// code replaces this address in the answer, in the place the
    /// derived option already occupies.
    pub fn address(&self) -> Ipv4Addr {
        self.address
    }

    /// The prefix, in bits.
    pub fn prefix_length(&self) -> u8 {
        self.prefix_length
    }

    /// The subnet mask the prefix describes.
    ///
    /// `checked_shl` rather than a shift, because a prefix of zero
    /// would shift a 32-bit value by 32 and that is undefined for the
    /// operator and a panic in debug builds. There is no prefix above
    /// 32 to worry about: the constructor refused it.
    pub fn netmask(&self) -> Ipv4Addr {
        let shift = u32::from(ADDRESS_BITS.saturating_sub(self.prefix_length));
        Ipv4Addr::from_bits(u32::MAX.checked_shl(shift).unwrap_or(0))
    }

    /// The broadcast address of the subnet the prefix describes.
    pub fn broadcast(&self) -> Ipv4Addr {
        Ipv4Addr::from_bits(self.address.to_bits() | !self.netmask().to_bits())
    }
}

/// How long an address is given out for, and the two times derived
/// from it.
///
/// A type rather than a number because the narrowing is real: the
/// store holds the configured value as a signed 64-bit count of
/// seconds and the option is an unsigned 32-bit one, so the refusal
/// belongs where the width of the field is known rather than at the
/// call site that happened to do the conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LeaseSeconds(u32);

/// The shortest lease the two derived times can be derived from.
///
/// Below this, half the lease and seven-eighths of it are both zero,
/// which tells a client to renew immediately and gives it no interval
/// to do it in. The bound is here as well as in the store because this
/// is the layer that does the deriving: the store refuses an operator
/// who types one, and this refuses a row that reached the column some
/// other way, which is the only way a value this short can arrive.
const SHORTEST_DERIVABLE_LEASE: u32 = 2;

impl LeaseSeconds {
    /// The lease time a network is configured with.
    ///
    /// Three values are refused, and all three are answers no client
    /// can use rather than shorter leases: zero, anything the option's
    /// 32 bits cannot carry, and anything below
    /// [`SHORTEST_DERIVABLE_LEASE`]. The store refuses all three too,
    /// and that is not a duplicate of this -- a refusal there is a
    /// sentence an operator reads about a number they typed, and a
    /// refusal here is what stops a row that arrived around the API
    /// being served to a client.
    pub fn new(seconds: i64) -> Result<Self> {
        match u32::try_from(seconds) {
            Ok(0) | Err(_) => Err(Error::LeaseTimeNotRepresentable { seconds }),
            Ok(seconds) if seconds < SHORTEST_DERIVABLE_LEASE => Err(Error::LeaseTimeTooShort {
                seconds,
                shortest: SHORTEST_DERIVABLE_LEASE,
            }),
            Ok(seconds) => Ok(LeaseSeconds(seconds)),
        }
    }

    /// The lease time itself, for option 51.
    pub fn seconds(self) -> u32 {
        self.0
    }

    /// Option 58: when the client should start renewing, at half the
    /// lease. A measured fraction, not a chosen one.
    pub fn renewal(self) -> u32 {
        self.0 / 2
    }

    /// Option 59: when the client should start looking for another
    /// server, at seven-eighths of the lease. Also measured.
    ///
    /// Computed in 64 bits and narrowed, so that the multiplication
    /// cannot wrap for a lease near the top of the type. Seven
    /// eighths of a `u32` fits in a `u32`, so the conversion back
    /// cannot fail; the saturation is there because this layer does
    /// not panic to prove an arithmetic fact.
    pub fn rebinding(self) -> u32 {
        u32::try_from(u64::from(self.0) * 7 / 8).unwrap_or(u32::MAX)
    }
}

/// The name a client asked to be called, as an answer may echo it.
///
/// A type rather than a string for the reason [`LeaseSeconds`] is
/// one: the value crosses a field whose length is a single octet, and
/// the narrowing belongs where the width of the field is known rather
/// than at whichever call site happened to be holding the text.
///
/// What is checked here is only that width. The *grammar* is not this
/// layer's and is deliberately not restated: one label of letters,
/// digits and hyphens is `teneral_store::client_name`, which is the
/// one place in this project that decides what a client may call
/// itself, and the decision layer has already been through it before
/// a name reaches here. A second copy of that rule in this file is
/// the thing most likely to drift, and what it would cost is a name
/// stored in one shape and echoed in another.
///
/// Nothing rather than a refusal, because a name that will not fit is
/// a name the client does not get echoed and not a reason to fail to
/// answer it at all. That is the same ruling the parser makes about an
/// option whose value will not decode: it costs the option and not the
/// answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientName {
    /// The name itself.
    name: String,
    /// Its length as the option's length byte carries it, computed
    /// once here so that nothing below does arithmetic on a runtime
    /// length while building a datagram.
    length: u8,
}

impl ClientName {
    /// The name, if it is one an answer can carry.
    pub fn new(name: &str) -> Option<Self> {
        if name.is_empty() || name.len() > LONGEST_CLIENT_NAME {
            return None;
        }
        // Infallible after the bound above, and written as a
        // conversion rather than a cast because nothing in this crate
        // narrows a length with an operator that can wrap.
        let length = u8::try_from(name.len()).ok()?;

        Some(ClientName {
            name: name.to_owned(),
            length,
        })
    }

    /// The name as it is echoed.
    pub fn as_str(&self) -> &str {
        &self.name
    }
}

/// The domain name an answer tells a client to append to its own, as
/// option 15 carries it.
///
/// A type rather than a string for the reason [`ClientName`] is one:
/// the value crosses a field whose length is a single octet, and the
/// narrowing belongs where the width of the field is known rather than
/// at whichever call site happened to be holding the text.
///
/// What is checked here is only that width. The *grammar* is not this
/// layer's: a zone's suffix is validated by the store when an operator
/// writes it, which is the one place in this project that decides what
/// a zone may be called, and a second copy of that rule here is the
/// thing most likely to drift.
///
/// Nothing rather than a refusal, for the same reason as a client's
/// name: a suffix that will not fit is a suffix the client is not told
/// about, and not a reason to leave it without an address. The store
/// holds a suffix no longer than a name may be on the wire, so this is
/// a bound nothing configurable reaches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DomainName {
    /// The suffix itself, without a trailing dot.
    name: String,
    /// Its length as the option's length byte carries it, computed
    /// once here so that nothing below does arithmetic on a runtime
    /// length while building a datagram.
    length: u8,
}

impl DomainName {
    /// The suffix, if it is one an answer can carry.
    pub fn new(name: &str) -> Option<Self> {
        if name.is_empty() || name.len() > LONGEST_DOMAIN_NAME {
            return None;
        }
        let length = u8::try_from(name.len()).ok()?;

        Some(DomainName {
            name: name.to_owned(),
            length,
        })
    }

    /// The suffix as it is sent.
    pub fn as_str(&self) -> &str {
        &self.name
    }
}

/// One route of a classless static route option, as the wire carries
/// it.
///
/// RFC 3442 section 2 describes a route as a destination descriptor
/// and a router: a prefix length, then only the octets of the
/// destination that the prefix length makes significant, then four
/// octets of router. A prefix length of zero makes none of them
/// significant, so a default route is five octets and nothing else --
/// which is the case a reader of that section gets wrong, and the one
/// a household's own configuration is mostly made of.
///
/// A type rather than three values for the reason [`LeaseSeconds`] is
/// one: the two refusals below are statements about what the field can
/// carry, and they belong where the shape of the field is known rather
/// than at whichever call site happened to be holding a prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    /// How many leading bits of the destination are significant.
    prefix_length: u8,
    /// The destination network, with nothing set below the prefix.
    destination: Ipv4Addr,
    /// The router that destination's traffic goes to.
    router: Ipv4Addr,
}

impl Route {
    /// A route to `destination` of `prefix_length` bits, by way of
    /// `router`.
    ///
    /// Two refusals, and neither is a case an operator can reach: the
    /// store parses a configured value before storing it and refuses
    /// both. They are here because this is the layer that drops the
    /// insignificant octets, and a destination whose bits below the
    /// prefix were dropped rather than refused would be a different
    /// route from the one somebody configured -- carried for the life
    /// of a lease, by every client on the network.
    pub fn new(prefix_length: u8, destination: Ipv4Addr, router: Ipv4Addr) -> Result<Self> {
        if prefix_length > ADDRESS_BITS {
            return Err(Error::PrefixTooLong { prefix_length });
        }
        // `checked_shl` rather than a shift for the reason
        // `ServerFacts::netmask` uses one: a prefix of zero would
        // shift a 32-bit value by 32, which is undefined for the
        // operator and a panic in a debug build.
        let shift = u32::from(ADDRESS_BITS.saturating_sub(prefix_length));
        let significant = u32::MAX.checked_shl(shift).unwrap_or(0);
        if destination.to_bits() & !significant != 0 {
            return Err(Error::DestinationBelowItsPrefix {
                destination,
                prefix_length,
            });
        }

        Ok(Route {
            prefix_length,
            destination,
            router,
        })
    }

    /// How many octets of the destination travel: the significant
    /// ones, rounded up to a whole octet.
    fn destination_octets(self) -> usize {
        usize::from(self.prefix_length).div_ceil(8)
    }

    /// How many octets this route occupies in an option's value.
    fn octets(self) -> usize {
        1 + self.destination_octets() + 4
    }

    /// Write it, as RFC 3442 section 2 has it.
    fn write(self, value: &mut Vec<u8>) {
        value.push(self.prefix_length);
        value.extend_from_slice(&self.destination.octets()[..self.destination_octets()]);
        value.extend_from_slice(&self.router.octets());
    }
}

/// One option an operator configured a value for, encoded.
///
/// The value's octets and the length byte that describes them are both
/// computed here, when this is built, which is the arrangement
/// [`ClientName`] and [`DomainName`] already have and is for the same
/// reason: the function that assembles a datagram does no arithmetic
/// on a runtime length. Encoding here rather than there is also what
/// keeps [`Answer::encode`] infallible now that the options it writes
/// are not all of a fixed width.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfiguredOption {
    /// The code this is the value of.
    code: u8,
    /// The value, as the wire carries it.
    value: Vec<u8>,
    /// Its length as the option's length byte carries it, computed
    /// once here so that nothing below does arithmetic on a runtime
    /// length while building a datagram.
    length: u8,
}

impl ConfiguredOption {
    /// A list of addresses: codes 3, 4, 6, 42 and 44.
    ///
    /// Four octets each, so a length that is a multiple of four with a
    /// minimum of four -- which RFC 2132 sections 3.5, 3.6, 3.8, 8.3
    /// and 8.5 each say of their own code in nearly the same words.
    /// The five differ in what the addresses are *for* and in nothing
    /// this function can see, which is why there is one of it.
    pub fn addresses(code: u8, addresses: &[Ipv4Addr]) -> Option<Self> {
        let mut value = Vec::with_capacity(addresses.len() * 4);
        for address in addresses {
            value.extend_from_slice(&address.octets());
        }

        ConfiguredOption::new(code, value)
    }

    /// A list of domain names: code 119.
    ///
    /// RFC 3397 section 2 carries them as the names of RFC 1035
    /// section 3.1, one after another with no separator and no count,
    /// and permits the message compression of RFC 1035 section 4.1.4
    /// between them. This compresses, and that is a decision with a
    /// measurement behind it: the reference implementation was
    /// observed sharing the suffix two search domains have in common,
    /// twenty octets against the thirty-one writing them out costs,
    /// with the pointers counted from the start of the option's own
    /// value rather than of the message
    /// (`dhcp-domain-search-is-compressed`). Matching it is what keeps
    /// the differential rig comparing these bytes instead of
    /// recording one more difference, and the store's refusal is
    /// measured without compression precisely so that compressing here
    /// is free: what this writes can only be shorter than what that
    /// bound allowed.
    ///
    /// A name with an empty label or one past [`LONGEST_LABEL`] is
    /// nothing rather than a refusal, like every other value this
    /// layer cannot carry. The store refuses both.
    pub fn names<S: AsRef<str>>(code: u8, names: &[S]) -> Option<Self> {
        let mut value: Vec<u8> = Vec::new();
        // Where each suffix already written begins, so that a later
        // name ending in the same labels can point at it. A list and
        // not a map: there are a handful of names in a search list,
        // the lookup is a string comparison either way, and the order
        // is the order they were written in -- which is what makes the
        // offsets readable in a failure.
        let mut written: Vec<(&str, usize)> = Vec::new();

        for name in names {
            let mut rest = name.as_ref();
            if rest.is_empty() {
                // Not a name. A name that is only the root is not one
                // either, and falls to the empty label below.
                return None;
            }
            loop {
                if rest.is_empty() {
                    // The root, which ends a name written out in full.
                    // Never pointed at, and never registered to be:
                    // two names sharing nothing were measured both
                    // written out with no pointer between them, and a
                    // pointer at a root costs the same two octets the
                    // zero it replaces costs one of.
                    value.push(0);
                    break;
                }
                if let Some((_, offset)) = written.iter().find(|(suffix, _)| *suffix == rest) {
                    let pointer = u16::try_from(*offset).ok()? | POINTER_MARK;
                    value.extend_from_slice(&pointer.to_be_bytes());
                    break;
                }
                if value.len() <= LONGEST_POINTER_OFFSET {
                    written.push((rest, value.len()));
                }

                let (label, remainder) = match rest.split_once('.') {
                    Some((label, remainder)) => (label, remainder),
                    None => (rest, ""),
                };
                if label.is_empty() || label.len() > LONGEST_LABEL {
                    return None;
                }
                value.push(u8::try_from(label.len()).ok()?);
                value.extend_from_slice(label.as_bytes());
                rest = remainder;
            }
        }

        ConfiguredOption::new(code, value)
    }

    /// A list of routes: code 121.
    pub fn routes(code: u8, routes: &[Route]) -> Option<Self> {
        let mut value = Vec::with_capacity(routes.iter().map(|route| route.octets()).sum());
        for route in routes {
            route.write(&mut value);
        }

        ConfiguredOption::new(code, value)
    }

    /// The code and a value an option's length byte can describe.
    ///
    /// Nothing rather than a refusal, which is the ruling this layer
    /// already makes about a client's name and a zone's suffix: a
    /// value that will not fit is one the client is not told, and not
    /// a reason to leave it without an address. An empty value is
    /// nothing for the same reason it is in the store -- a code
    /// announced with no value is an answer that says nothing -- and
    /// the length bound is one the store refuses above, measured
    /// without the compression above, so a row an operator wrote
    /// cannot reach it.
    fn new(code: u8, value: Vec<u8>) -> Option<Self> {
        if value.is_empty() || value.len() > LONGEST_OPTION_VALUE {
            return None;
        }
        // Infallible after the bound above, and written as a
        // conversion rather than a cast because nothing in this crate
        // narrows a length with an operator that can wrap.
        let length = u8::try_from(value.len()).ok()?;

        Some(ConfiguredOption {
            code,
            value,
            length,
        })
    }

    /// The code this is the value of.
    pub fn code(&self) -> u8 {
        self.code
    }

    /// How many octets the value occupies, which is what the option's
    /// length byte says.
    ///
    /// Public because it is half of an assertion the store cannot
    /// make: a value the store accepted was measured against its
    /// uncompressed length, and what this writes must be no longer
    /// than that. The obligation runs one way only, compression being
    /// the whole reason the two differ.
    pub fn value_len(&self) -> usize {
        self.value.len()
    }
}

/// What a network's own rows say an answer carries.
///
/// [`ServerFacts`] is what the arrival interface was observed to hold;
/// this is what an operator wrote. The two are separate values because
/// they fail differently -- a wrong [`ServerFacts`] is a misread
/// interface and a wrong one of these is a row somebody typed -- and
/// because an answer assembled from one network's interface and
/// another network's rows would be an answer nobody could reconstruct
/// afterwards.
///
/// Nothing here is a decision this layer makes. Which of a network's
/// zones gives the suffix, and which codes have a configured value at
/// all, are settled before an answer is built; this layer is handed
/// the results or nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NetworkFacts {
    /// The suffix of the one zone the network publishes, where it
    /// publishes exactly one.
    domain: Option<DomainName>,
    /// A value per code the network configures, lowest code first and
    /// at most one per code.
    options: Vec<ConfiguredOption>,
}

impl NetworkFacts {
    /// Nothing configured: no zone to name and no option value, which
    /// is what every network in the topology this front-end was built
    /// for still says.
    pub fn none() -> Self {
        NetworkFacts::default()
    }

    /// The suffix option 15 carries, and a value per configured code.
    ///
    /// The options are put into ascending code order here, once, so
    /// that the order they reach the wire in is a property of this
    /// type rather than of whichever order a caller's rows came back
    /// in. A code appearing twice keeps the first value: the table
    /// these come from is keyed by network and code and cannot produce
    /// two, and the alternative to picking one is an answer that
    /// depends on row order.
    pub fn new(domain: Option<DomainName>, options: Vec<ConfiguredOption>) -> Self {
        let mut options = options;
        options.sort_by_key(ConfiguredOption::code);
        options.dedup_by_key(|option| option.code());

        NetworkFacts { domain, options }
    }

    /// The suffix, where there is one.
    fn domain(&self) -> Option<&DomainName> {
        self.domain.as_ref()
    }

    /// The configured value for `code`, where the network has one.
    fn value_for(&self, code: u8) -> Option<&ConfiguredOption> {
        self.options.iter().find(|option| option.code == code)
    }

    /// Every configured option with no derived place of its own,
    /// lowest code first.
    fn beyond_the_derived(&self) -> impl Iterator<Item = &ConfiguredOption> {
        self.options
            .iter()
            .filter(|option| !DERIVED_CODES.contains(&option.code))
    }
}

/// An answer, and the parameters the bytes are built from.
///
/// Built through the constructors below rather than by setting
/// fields, because which parameters an answer carries depends on
/// which answer it is: a refusal has no address and no lease time, and
/// an answer to an INFORM has the configuration and no lease. Each
/// constructor also takes the request it answers, which is how the
/// fields RFC 2131 requires a reply to echo come to be echoed without
/// a caller remembering to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    kind: AnswerKind,
    transaction: u32,
    broadcast: bool,
    hardware_type: u8,
    hardware_address: Vec<u8>,
    relay_address: Ipv4Addr,
    client_address: Ipv4Addr,
    server: ServerFacts,
    lease: Option<LeaseSeconds>,
    network: NetworkFacts,
    client_name: Option<ClientName>,
}

impl Answer {
    /// An OFFER: an address a client may have, and the configuration
    /// that comes with it.
    ///
    /// `network` is what the client's network's own rows say: the
    /// suffix of the one zone it publishes, where it publishes exactly
    /// one, and a value for each option code it configures. A
    /// parameter of every answer that describes a configuration rather
    /// than something this layer could look up, because both of those
    /// are store state and this layer holds none.
    pub fn offer(
        request: &Request,
        server: ServerFacts,
        address: Ipv4Addr,
        lease: LeaseSeconds,
        network: NetworkFacts,
    ) -> Self {
        Answer {
            network,
            ..Answer::echoing(AnswerKind::Offer, request, server, address, Some(lease))
        }
    }

    /// An ACK: the client has the address, for this long, and is
    /// called this if it asked and the name was its to have.
    ///
    /// `name` is a decision and not a copy of what arrived: the layer
    /// above passes one only where the client's network accepts
    /// client names, the name is one the store would hold, and
    /// nothing of higher standing in that network holds it already.
    /// Echoing a name in any other case is telling the client
    /// something untrue about what it is called, which is the half of
    /// the reference implementation's collision behaviour that a
    /// client can see.
    pub fn acknowledge(
        request: &Request,
        server: ServerFacts,
        address: Ipv4Addr,
        lease: LeaseSeconds,
        network: NetworkFacts,
        name: Option<ClientName>,
    ) -> Self {
        Answer {
            network,
            client_name: name,
            ..Answer::echoing(
                AnswerKind::Acknowledgement,
                request,
                server,
                address,
                Some(lease),
            )
        }
    }

    /// An ACK for an INFORM: the configuration, and no lease.
    ///
    /// The client already has its address and did not ask for one, so
    /// there is nothing to lease and `yiaddr` stays unspecified. A
    /// lease time here would be a lease on an address this server
    /// never gave out and may not even hold a record of.
    /// It carries option 15 like the other two, which is teneral's
    /// own reading rather than a measured one: an INFORM asks for
    /// exactly the configuration an answer derives, and the suffix is
    /// derived the same way as the mask and the router that answer
    /// already carries. Telling a client that asked for its
    /// configuration everything except its domain would be answering
    /// one client differently from another for no reason either could
    /// see. The same argument carries the configured options: a client
    /// that asked for its configuration is asking for the routers and
    /// the resolvers an operator wrote down, which is the whole of
    /// what those rows are.
    pub fn inform(request: &Request, server: ServerFacts, network: NetworkFacts) -> Self {
        Answer {
            network,
            ..Answer::echoing(
                AnswerKind::Acknowledgement,
                request,
                server,
                Ipv4Addr::UNSPECIFIED,
                None,
            )
        }
    }

    /// A NAK: whatever the client asked for, it may not have it here.
    ///
    /// Carries the message type and the server identifier and nothing
    /// else. A refusal that carried a mask and a router would be
    /// describing a network the client is being told it is not on.
    pub fn refuse(request: &Request, server: ServerFacts) -> Self {
        Answer::echoing(
            AnswerKind::Refusal,
            request,
            server,
            Ipv4Addr::UNSPECIFIED,
            None,
        )
    }

    /// The fields every answer takes from the request it answers.
    ///
    /// One place, so that an answer with the wrong transaction or the
    /// wrong hardware address is not a mistake a later constructor can
    /// make.
    fn echoing(
        kind: AnswerKind,
        request: &Request,
        server: ServerFacts,
        client_address: Ipv4Addr,
        lease: Option<LeaseSeconds>,
    ) -> Self {
        Answer {
            kind,
            transaction: request.transaction,
            broadcast: request.broadcast,
            hardware_type: request.hardware_type,
            hardware_address: request.hardware_address.clone(),
            relay_address: request.relay_address,
            client_address,
            server,
            lease,
            // Both set by the constructors that may carry one. A
            // refusal describes no configuration at all, so it carries
            // neither; and only an acknowledgement ever carries a
            // client's name, which is where the reference
            // implementation was measured putting it too.
            network: NetworkFacts::none(),
            client_name: None,
        }
    }

    /// Which answer this is.
    pub fn kind(&self) -> AnswerKind {
        self.kind
    }

    /// The address being offered or acknowledged, or the unspecified
    /// address where there is none.
    ///
    /// The datapath needs it: a reply to a client that has no address
    /// yet is unicast to the address it is being given, which only
    /// works below the IP layer.
    pub fn client_address(&self) -> Ipv4Addr {
        self.client_address
    }

    /// The hardware address the reply is for, which is the only
    /// address a client with no IP address can be reached at.
    pub fn hardware_address(&self) -> &[u8] {
        &self.hardware_address
    }

    /// Whether the client asked for a broadcast reply.
    pub fn broadcast(&self) -> bool {
        self.broadcast
    }

    /// The datagram, as it goes on the wire.
    ///
    /// Infallible, and that is a property of the inputs rather than of
    /// optimism: a `Request` carries a hardware address of at most
    /// sixteen octets, a `ServerFacts` carries a prefix of at most
    /// thirty-two bits, and every option written below carries a
    /// length its own type computed before it got here. There is no
    /// length here that a byte cannot describe and no offset that
    /// could be wrong, because the fields are pushed in the order RFC
    /// 2131 lists them rather than written into a buffer at computed
    /// positions.
    ///
    /// The result is padded out to [`BOOTP_MINIMUM_BYTES`], which is a
    /// floor and not a size: an answer whose options run past it is
    /// sent whole rather than truncated.
    pub fn encode(&self) -> Vec<u8> {
        let mut frame = Vec::with_capacity(self.datagram_bytes());

        // The fixed BOOTP header, field by field, in order. `op`,
        // `htype`, `hlen`, `hops`: `hlen` describes the address
        // written below rather than being copied from the request --
        // the two agree, and the one that is right is the one that
        // matches the bytes -- and `hops` is a relay's business, which
        // a server sets none of.
        frame.extend_from_slice(&[
            BOOT_REPLY,
            self.hardware_type,
            hardware_length(&self.hardware_address),
            0,
        ]);
        frame.extend_from_slice(&self.transaction.to_be_bytes());
        // `secs` is the client's count of how long it has been trying.
        frame.extend_from_slice(&0_u16.to_be_bytes());
        frame.extend_from_slice(&self.flags().to_be_bytes());
        // `ciaddr` is the client's own, and a reply does not set it.
        frame.extend_from_slice(&Ipv4Addr::UNSPECIFIED.octets());
        frame.extend_from_slice(&self.client_address.octets());
        // `siaddr` names a boot server, which this front-end has none
        // of.
        frame.extend_from_slice(&Ipv4Addr::UNSPECIFIED.octets());
        // `giaddr` is echoed so that a relay could route the reply.
        frame.extend_from_slice(&self.relay_address.octets());
        // `chaddr` is sixteen octets whatever `hlen` says, which is
        // the defect this module guards against seen from the other
        // side: a reply that wrote only `hlen` octets here would
        // misalign every field after it.
        frame.extend_from_slice(&self.hardware_address);
        pad(
            &mut frame,
            CHADDR_BYTES.saturating_sub(self.hardware_address.len()),
        );
        // `sname` and `file`, both empty.
        pad(&mut frame, SNAME_BYTES + FILE_BYTES);
        frame.extend_from_slice(&MAGIC_COOKIE);

        // The options. The derived ones are in the order they were
        // measured in -- nine for an answer that carries a lease, one
        // more for each of a domain and a client's name, six for an
        // answer to an INFORM and two for a refusal -- and the
        // configured ones are in the order this module's own
        // documentation sets out and gives its reasons for.
        push_byte(&mut frame, OPTION_MESSAGE_TYPE, self.kind.code());
        push_address(&mut frame, OPTION_SERVER_IDENTIFIER, self.server.address());
        if let Some(lease) = self.lease {
            push_seconds(&mut frame, OPTION_LEASE_TIME, lease.seconds());
            push_seconds(&mut frame, OPTION_RENEWAL_TIME, lease.renewal());
            push_seconds(&mut frame, OPTION_REBINDING_TIME, lease.rebinding());
        }
        if self.kind != AnswerKind::Refusal {
            push_address(&mut frame, OPTION_SUBNET_MASK, self.server.netmask());
            push_address(
                &mut frame,
                OPTION_BROADCAST_ADDRESS,
                self.server.broadcast(),
            );
            // Eighth and ninth, where they were measured, whether the
            // value is the interface's address or the one an operator
            // configured over it. A configured value replaces the
            // derivation in place rather than moving the option: the
            // position is measured and the value is not.
            push_configured_or(
                &mut frame,
                OPTION_ROUTER,
                &self.network,
                self.server.address(),
            );
            push_configured_or(
                &mut frame,
                OPTION_DOMAIN_NAME_SERVER,
                &self.network,
                self.server.address(),
            );
            // Tenth, immediately after option 6, which is where the
            // reference implementation was measured putting it. Inside
            // the refusal's guard because a refusal describes no
            // configuration, and after the nameserver rather than at
            // the end because the position is measured and not ours to
            // choose.
            if let Some(domain) = self.network.domain() {
                push_text(
                    &mut frame,
                    OPTION_DOMAIN_NAME,
                    domain.as_str(),
                    domain.length,
                );
            }
            // Then every configured code with no measured place of its
            // own, lowest code first. Inside the refusal's guard for
            // the reason the domain is: a refusal describes no
            // configuration, so it carries none of it.
            for option in self.network.beyond_the_derived() {
                push_configured(&mut frame, option);
            }
        }
        // Last of the lot, which is where the reference implementation
        // was measured putting it -- eleventh in an answer that also
        // carries a domain. Only an acknowledgement ever has one to
        // put there.
        if let Some(name) = &self.client_name {
            push_text(&mut frame, OPTION_HOST_NAME, name.as_str(), name.length);
        }
        frame.push(OPTION_END);

        // The padding goes after the terminator, not before it: the
        // options area ends where the end option says it does, and a
        // receiver that stops reading there must still see a datagram
        // long enough to pass RFC 1542's length check. Zero octets
        // because that is the pad option, so a receiver that keeps
        // walking past the terminator reads padding rather than
        // nonsense.
        let shortfall = BOOTP_MINIMUM_BYTES.saturating_sub(frame.len());
        pad(&mut frame, shortfall);

        frame
    }

    /// How many octets [`Answer::encode`] will produce, which is what
    /// it reserves.
    ///
    /// Exact rather than a worst case, and that replaced a constant
    /// standing for the largest answer this layer could build. Once an
    /// option's value is variable-width that constant is no number
    /// anybody would want to reserve: seven configured options at the
    /// bound the store refuses above come to some two kilobytes, which
    /// would then be reserved for every answer in order to size one.
    /// Computed per answer it reserves what that answer needs, so no
    /// reply reallocates and none over-reserves.
    ///
    /// It is also an assertion rather than only a capacity. This sum
    /// and the sequence of pushes in `encode` are two statements of
    /// one option set, so a test comparing them catches an option
    /// written and not counted -- which is the drift a worst-case
    /// constant was there to absorb rather than to notice.
    pub(crate) fn datagram_bytes(&self) -> usize {
        (FIXED_BYTES + self.options_bytes()).max(BOOTP_MINIMUM_BYTES)
    }

    /// How many octets of options the answer carries, terminator
    /// included and padding excluded.
    fn options_bytes(&self) -> usize {
        // The message type, one octet of value, and the server
        // identifier, four.
        let mut octets = 3 + 6;
        if self.lease.is_some() {
            // The lease time and the two times derived from it.
            octets += 3 * 6;
        }
        if self.kind != AnswerKind::Refusal {
            // The mask and the broadcast address.
            octets += 2 * 6;
            // The router and the nameserver, each one address derived
            // or whatever the network configured in its place.
            for code in DERIVED_CODES {
                octets += match self.network.value_for(code) {
                    Some(option) => 2 + option.value.len(),
                    None => 6,
                };
            }
            if let Some(domain) = self.network.domain() {
                octets += 2 + usize::from(domain.length);
            }
            for option in self.network.beyond_the_derived() {
                octets += 2 + option.value.len();
            }
        }
        if let Some(name) = &self.client_name {
            octets += 2 + usize::from(name.length);
        }

        // The end option.
        octets + 1
    }

    /// The BOOTP flags word.
    ///
    /// The broadcast bit is carried back as the client set it. The
    /// flag is read as a request for broadcast and never as permission
    /// to unicast -- a client that cleared it was observed accepting a
    /// broadcast reply in every transaction measured -- so what is in
    /// the reply's flags is a record of what the client asked for and
    /// not a decision about how the reply is sent. That decision
    /// belongs to the datapath.
    fn flags(&self) -> u16 {
        if self.broadcast { 0x8000 } else { 0 }
    }
}

/// `hlen` for an address of this length.
///
/// A `Request`'s hardware address is at most sixteen octets, so the
/// conversion cannot fail; the saturation is there because this layer
/// does not panic to prove that.
fn hardware_length(address: &[u8]) -> u8 {
    u8::try_from(address.len()).unwrap_or(u8::MAX)
}

/// Append `count` zero octets.
fn pad(frame: &mut Vec<u8>, count: usize) {
    frame.extend(std::iter::repeat_n(0_u8, count));
}

/// Append a one-octet option.
///
/// Three helpers rather than one taking a slice, so that no option's
/// length byte is derived from a runtime length at all: each of them
/// writes a width that is a literal beside the value it describes.
fn push_byte(frame: &mut Vec<u8>, code: u8, value: u8) {
    frame.extend_from_slice(&[code, 1, value]);
}

/// Append an option whose value is one IPv4 address.
fn push_address(frame: &mut Vec<u8>, code: u8, value: Ipv4Addr) {
    frame.extend_from_slice(&[code, 4]);
    frame.extend_from_slice(&value.octets());
}

/// Append an option whose value is a count of seconds.
fn push_seconds(frame: &mut Vec<u8>, code: u8, value: u32) {
    frame.extend_from_slice(&[code, 4]);
    frame.extend_from_slice(&value.to_be_bytes());
}

/// Append the configured value for `code`, or `derived` where the
/// network configured none.
///
/// One function because the choice is the whole of what makes option
/// 3 and option 6 configurable, and a second copy of it would be a
/// second place for a network's router to come out derived.
fn push_configured_or(frame: &mut Vec<u8>, code: u8, network: &NetworkFacts, derived: Ipv4Addr) {
    match network.value_for(code) {
        Some(option) => push_configured(frame, option),
        None => push_address(frame, code, derived),
    }
}

/// Append an option whose value an operator configured.
///
/// The length written is the one [`ConfiguredOption`] computed when it
/// was built, for the reason [`push_text`] writes the one its own type
/// computed: this function cannot be handed a value whose length an
/// octet will not describe, so there is no arithmetic to get wrong
/// while a datagram is being assembled.
fn push_configured(frame: &mut Vec<u8>, option: &ConfiguredOption) {
    frame.extend_from_slice(&[option.code, option.length]);
    frame.extend_from_slice(&option.value);
}

/// Append an option whose value is text of a length its own type
/// already measured.
///
/// The two options here whose length is not a literal, and the length
/// written is the one [`ClientName`] or [`DomainName`] computed when it
/// was built rather than a conversion done here. That is the whole
/// reason those types exist: this function cannot be handed text whose
/// length an octet will not describe, so there is no arithmetic to get
/// wrong and nothing to saturate while a datagram is being assembled.
fn push_text(frame: &mut Vec<u8>, code: u8, text: &str, length: u8) {
    frame.extend_from_slice(&[code, length]);
    frame.extend_from_slice(text.as_bytes());
}
