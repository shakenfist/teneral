//! The generated types, and the conversions between them and the
//! store's.
//!
//! Everything in [`self`] below the conversions is generated from
//! `proto/teneral.v1.proto` into `OUT_DIR` and included here. Nothing
//! generated is committed, so this module is the only place in the
//! crate that knows where the generated code came from.

// The generated code. `include!` rather than a path attribute because
// `OUT_DIR` is only knowable at compile time, and a module of its own
// so that an allow this generated code needs is scoped to it and
// reaches nothing hand-written.
mod generated {
    include!(concat!(env!("OUT_DIR"), "/teneral.v1.rs"));
}

pub use generated::*;

use std::net::Ipv4Addr;

use teneral_store::{
    Capability as StoreCapability, Cursor as StoreCursor, DhcpOptionCode as StoreDhcpOptionCode,
    EventKind as StoreEventKind, RecordData as StoreRecordData, RecordType as StoreRecordType,
    Selector as StoreSelector, SelectorKind as StoreSelectorKind, Token as StoreToken, TokenScope,
};

/// The store's position, as the wire carries it.
///
/// A function in one place rather than a `From` written at each call
/// site, so that a position cannot reach the wire with its epoch left
/// off -- which would be a sequence number a consumer could compare
/// against another store's.
pub fn cursor(position: &StoreCursor) -> Cursor {
    Cursor {
        epoch: position.epoch().as_str().to_owned(),
        sequence: position.sequence(),
    }
}

/// A capability, as the wire carries it.
///
/// An exhaustive match and not a cast: the two enumerations are
/// independent by design -- one is stored in a database, the other is
/// a field number on a wire -- and a cast between them would make
/// their numbering a thing nobody may change.
pub fn capability(capability: StoreCapability) -> Capability {
    match capability {
        StoreCapability::Read => Capability::Read,
        StoreCapability::Write => Capability::Write,
        StoreCapability::Watch => Capability::Watch,
        StoreCapability::Admin => Capability::Admin,
    }
}

/// The capability a wire value names, or `None` for one this build
/// does not know.
///
/// `None` rather than a default, because a capability that arrived as
/// a number this build cannot name is a request to be refused and not
/// a permission to be guessed at. The unspecified value lands there
/// too: a field nobody set is not a capability.
pub fn capability_from_wire(value: Capability) -> Option<StoreCapability> {
    match value {
        Capability::Read => Some(StoreCapability::Read),
        Capability::Write => Some(StoreCapability::Write),
        Capability::Watch => Some(StoreCapability::Watch),
        Capability::Admin => Some(StoreCapability::Admin),
        Capability::Unspecified => None,
    }
}

/// A token's scope, as the wire carries it.
pub fn scope(scope: &TokenScope) -> Scope {
    let reach = match scope {
        TokenScope::EveryNetwork => scope::Reach::EveryNetwork(EveryNetwork {}),
        TokenScope::Networks(names) => scope::Reach::Networks(NetworkNames {
            names: names.clone(),
        }),
    };

    Scope { reach: Some(reach) }
}

/// The scope a wire value names, or `None` if it named nothing.
///
/// A scope that said nothing is refused rather than read as every
/// network. The commonest way to widen a scope by accident is to leave
/// the field empty, which is why the every-network form is a value a
/// caller had to write.
pub fn scope_from_wire(scope: &Scope) -> Option<TokenScope> {
    match scope.reach.as_ref()? {
        scope::Reach::EveryNetwork(_) => Some(TokenScope::EveryNetwork),
        scope::Reach::Networks(names) => Some(TokenScope::Networks(names.names.clone())),
    }
}

/// A selector kind, as the wire carries it.
///
/// An exhaustive match and not a cast, for the reason a capability is:
/// one of these enumerations is a precedence order the store walks and
/// the other is a set of field numbers, and a cast between them would
/// make the precedence a thing nobody may reorder.
pub fn selector_kind(kind: StoreSelectorKind) -> SelectorKind {
    match kind {
        StoreSelectorKind::ClientId => SelectorKind::ClientId,
        StoreSelectorKind::DuidIaid => SelectorKind::DuidIaid,
        StoreSelectorKind::Mac => SelectorKind::Mac,
        StoreSelectorKind::UserClass => SelectorKind::UserClass,
        StoreSelectorKind::VendorClass => SelectorKind::VendorClass,
    }
}

/// The selector kind a wire value names, or `None` for one this build
/// does not know.
///
/// `None` rather than a default, because a kind that arrived as a
/// number this build cannot name is a request to be refused: guessing
/// would configure a binding against an attribute nobody named. The
/// unspecified value lands here too, a field nobody set not being a
/// selector kind.
pub fn selector_kind_from_wire(value: SelectorKind) -> Option<StoreSelectorKind> {
    match value {
        SelectorKind::ClientId => Some(StoreSelectorKind::ClientId),
        SelectorKind::DuidIaid => Some(StoreSelectorKind::DuidIaid),
        SelectorKind::Mac => Some(StoreSelectorKind::Mac),
        SelectorKind::UserClass => Some(StoreSelectorKind::UserClass),
        SelectorKind::VendorClass => Some(StoreSelectorKind::VendorClass),
        SelectorKind::Unspecified => None,
    }
}

/// A kind of resource, as the wire carries it.
///
/// An exhaustive match and not a cast, for the reason a capability is:
/// the store's list is what its event log holds and the wire's is a
/// set of field numbers, and a cast between them would make either
/// one's numbering a thing nobody may change.
pub fn resource_kind(kind: StoreEventKind) -> ResourceKind {
    match kind {
        StoreEventKind::Network => ResourceKind::Network,
        StoreEventKind::Attachment => ResourceKind::Attachment,
        StoreEventKind::AddressRange => ResourceKind::AddressRange,
        StoreEventKind::Binding => ResourceKind::Binding,
        StoreEventKind::Lease => ResourceKind::Lease,
        StoreEventKind::Zone => ResourceKind::Zone,
        StoreEventKind::StaticRecord => ResourceKind::StaticRecord,
        StoreEventKind::UpstreamResolver => ResourceKind::UpstreamResolver,
        StoreEventKind::DhcpOption => ResourceKind::DhcpOption,
        StoreEventKind::ForwardName => ResourceKind::ForwardName,
    }
}

/// The kind a wire value names, or `None` for one this build does not
/// serve.
///
/// `None` rather than a default, and a watch naming one is refused
/// rather than having it dropped from the subscription: a consumer
/// written against a fuller vocabulary should learn that it is talking
/// to an older daemon instead of watching a stream that never carries
/// what it asked for. The unspecified value lands here too, a field
/// nobody set not being a kind of resource.
pub fn resource_kind_from_wire(value: ResourceKind) -> Option<StoreEventKind> {
    match value {
        ResourceKind::Network => Some(StoreEventKind::Network),
        ResourceKind::Attachment => Some(StoreEventKind::Attachment),
        ResourceKind::AddressRange => Some(StoreEventKind::AddressRange),
        ResourceKind::Binding => Some(StoreEventKind::Binding),
        ResourceKind::Lease => Some(StoreEventKind::Lease),
        ResourceKind::Zone => Some(StoreEventKind::Zone),
        ResourceKind::StaticRecord => Some(StoreEventKind::StaticRecord),
        ResourceKind::UpstreamResolver => Some(StoreEventKind::UpstreamResolver),
        ResourceKind::DhcpOption => Some(StoreEventKind::DhcpOption),
        ResourceKind::ForwardName => Some(StoreEventKind::ForwardName),
        ResourceKind::Unspecified => None,
    }
}

/// A kind of record, as the wire carries it.
///
/// An exhaustive match and not a cast, for the reason a resource kind
/// is: the store's list is what a constrained column holds and the
/// wire's is a set of field numbers.
pub fn record_type(kind: StoreRecordType) -> RecordType {
    match kind {
        StoreRecordType::A => RecordType::A,
        StoreRecordType::Cname => RecordType::Cname,
        StoreRecordType::Txt => RecordType::Txt,
    }
}

/// The record type a wire value names, or `None` for one this build
/// does not serve.
///
/// `None` rather than a default, because a type this build cannot name
/// is a request to be refused: a record stored under a guessed type
/// would be an answer an operator configured and no query would ever
/// reach. The unspecified value lands here too, a field nobody set not
/// being a type.
pub fn record_type_from_wire(value: RecordType) -> Option<StoreRecordType> {
    match value {
        RecordType::A => Some(StoreRecordType::A),
        RecordType::Cname => Some(StoreRecordType::Cname),
        RecordType::Txt => Some(StoreRecordType::Txt),
        RecordType::Unspecified => None,
    }
}

/// The record a type and a presentation-form payload describe, or
/// `None` for a payload that type cannot carry.
///
/// The one place a record arrives from the wire as two fields and
/// leaves as one value, which is what makes a type and a payload that
/// disagree unrepresentable rather than merely refused: the store
/// holds `RecordData`, so there is no way to write a record whose data
/// is not of its type.
///
/// Through the store's own parser rather than one written here, which
/// is what makes the rdata this crate hands over canonical: the store
/// holds `rdata` as a component of the record's primary key, so a
/// second reading of an operator's text would be a second spelling of
/// one record. The refusal it returns is dropped to `None` because
/// this function's caller already builds the sentence a request is
/// refused with, naming the type.
pub fn record_data_from_wire(kind: StoreRecordType, rdata: &str) -> Option<StoreRecordData> {
    StoreRecordData::parse(kind, rdata).ok()
}

/// The record type the store spells `name`, or `None` for a spelling
/// this build does not know.
///
/// Through the store's own list rather than a second table of strings,
/// for the reason `selector_kind_named` is: a record reaches this crate
/// twice over, once typed and once as the JSON an event carries, where
/// its type is that string.
pub fn record_type_named(name: &str) -> Option<StoreRecordType> {
    StoreRecordType::ALL
        .into_iter()
        .find(|kind| kind.as_str() == name)
}

/// Every spelling a record type has, for a message that has to list
/// them.
///
/// Derived from the store's own list rather than written out, so a
/// refusal naming the types this build serves cannot name a different
/// set from the one it accepts.
pub fn record_type_spellings() -> Vec<&'static str> {
    StoreRecordType::ALL
        .into_iter()
        .map(StoreRecordType::as_str)
        .collect()
}

/// A DHCP option code, as the wire carries it.
///
/// An exhaustive match and not a cast, for the reason a record type
/// is. The two numberings happen to agree here -- both are the
/// protocol's own code -- and the match is what keeps that an
/// observation rather than a thing neither side may change.
pub fn dhcp_option_code(code: StoreDhcpOptionCode) -> DhcpOptionCode {
    match code {
        StoreDhcpOptionCode::Router => DhcpOptionCode::Router,
        StoreDhcpOptionCode::TimeServer => DhcpOptionCode::TimeServer,
        StoreDhcpOptionCode::DomainNameServer => DhcpOptionCode::DomainNameServer,
        StoreDhcpOptionCode::NtpServer => DhcpOptionCode::NtpServer,
        StoreDhcpOptionCode::NetbiosNameServer => DhcpOptionCode::NetbiosNameServer,
        StoreDhcpOptionCode::DomainSearch => DhcpOptionCode::DomainSearch,
        StoreDhcpOptionCode::ClasslessStaticRoute => DhcpOptionCode::ClasslessStaticRoute,
    }
}

/// The option code a wire value names, or `None` for one this build
/// does not serve.
///
/// `None` rather than a default, because a code this build cannot name
/// is a request to be refused: a value stored under a guessed code
/// would be an answer an operator configured and no client was ever
/// given. The unspecified value lands here too, a field nobody set not
/// being a code.
pub fn dhcp_option_code_from_wire(value: DhcpOptionCode) -> Option<StoreDhcpOptionCode> {
    match value {
        DhcpOptionCode::Router => Some(StoreDhcpOptionCode::Router),
        DhcpOptionCode::TimeServer => Some(StoreDhcpOptionCode::TimeServer),
        DhcpOptionCode::DomainNameServer => Some(StoreDhcpOptionCode::DomainNameServer),
        DhcpOptionCode::NtpServer => Some(StoreDhcpOptionCode::NtpServer),
        DhcpOptionCode::NetbiosNameServer => Some(StoreDhcpOptionCode::NetbiosNameServer),
        DhcpOptionCode::DomainSearch => Some(StoreDhcpOptionCode::DomainSearch),
        DhcpOptionCode::ClasslessStaticRoute => Some(StoreDhcpOptionCode::ClasslessStaticRoute),
        DhcpOptionCode::Unspecified => None,
    }
}

/// The option code the protocol numbers `number`, or `None` for one
/// this build does not serve.
///
/// Through the store's own list rather than a second table of numbers,
/// for the reason `record_type_named` is: an option value reaches this
/// crate twice over, once typed and once as the JSON an event carries,
/// where its code is that number.
pub fn dhcp_option_code_numbered(number: u8) -> Option<StoreDhcpOptionCode> {
    StoreDhcpOptionCode::from_number(number)
}

/// The option code the store spells `name`, or `None` for a spelling
/// this build does not know.
///
/// The hyphenated name rather than the number, because this is what a
/// person types: the number is what the column holds and what the
/// wire carries, and both are reached from here. A spelling accepted
/// here and refused by the daemon cannot exist, the list being the
/// store's own.
pub fn dhcp_option_code_named(name: &str) -> Option<StoreDhcpOptionCode> {
    StoreDhcpOptionCode::ALL
        .into_iter()
        .find(|code| code.as_str() == name)
}

/// Every spelling an option code has, with the number beside it, for a
/// message that has to list them.
///
/// Both halves, because an operator reading a refusal has the number
/// in front of them -- it is what the configuration grammar this
/// replaces is written in -- and the name is what they have to type.
pub fn dhcp_option_code_spellings() -> Vec<String> {
    StoreDhcpOptionCode::ALL
        .into_iter()
        .map(|code| format!("{} ({})", code.as_str(), code.number()))
        .collect()
}

/// The selector kind the store spells `name`, or `None` for a spelling
/// this build does not know.
///
/// Through the store's own list rather than a second table of strings,
/// so that the spelling in a database column and the spelling this
/// crate matches on cannot come apart. It is needed because a resource
/// reaches this crate twice over: once typed, and once as the JSON an
/// event carries, where a selector's kind is that string.
pub fn selector_kind_named(name: &str) -> Option<StoreSelectorKind> {
    StoreSelectorKind::ALL
        .into_iter()
        .find(|kind| kind.as_str() == name)
}

/// A selector, as the wire carries it.
pub fn selector(selector: &StoreSelector) -> Selector {
    Selector {
        kind: selector_kind(selector.kind()) as i32,
        value: selector.value().to_owned(),
    }
}

/// A credential, as the wire carries it, which is without its secret.
///
/// There is no field for the secret on this message at all, so the one
/// answer that can carry one is a mint. That is the structural half of
/// "returned exactly once".
pub fn token(token: &StoreToken) -> Token {
    Token {
        id: token.id.as_str().to_owned(),
        name: token.name.clone(),
        scope: Some(scope(&token.scope)),
        capabilities: token
            .capabilities
            .iter()
            .map(|held| capability(*held) as i32)
            .collect(),
        minted_by: token.minted_by.clone(),
        minted_at: token.minted_at,
        last_used_at: token.last_used_at,
    }
}

/// An address, as the wire carries it: a 32-bit number, most
/// significant octet first.
///
/// Total in both directions, which is the whole reason the wire
/// carries a number rather than dotted-quad text. No address on this
/// wire can fail to parse, so no operation needs a refusal for one.
pub fn address(address: Ipv4Addr) -> u32 {
    u32::from(address)
}

/// The address a wire value names.
pub fn address_from_wire(value: u32) -> Ipv4Addr {
    Ipv4Addr::from(value)
}

#[cfg(test)]
mod tests {
    use super::{
        Capability, ResourceKind, address, address_from_wire, capability, capability_from_wire,
        resource_kind, resource_kind_from_wire,
    };
    use std::net::Ipv4Addr;
    use teneral_store::{Capability as StoreCapability, EventKind as StoreEventKind};

    #[test]
    fn every_kind_of_resource_the_store_holds_survives_the_round_trip() {
        // The two lists are matched by hand, and a kind that mapped to
        // the wrong wire value would hand a consumer one resource's
        // state under another's name -- which a consumer applying it
        // would store as the wrong thing entirely.
        for kind in StoreEventKind::ALL {
            assert_eq!(resource_kind_from_wire(resource_kind(kind)), Some(kind));
        }
    }

    #[test]
    fn a_kind_of_resource_this_build_does_not_serve_is_not_read_as_one_it_does() {
        assert_eq!(resource_kind_from_wire(ResourceKind::Unspecified), None);
    }

    #[test]
    fn every_capability_survives_the_round_trip_to_the_wire_and_back() {
        // The two enumerations are matched by hand, so this is the
        // check that the hand did not slip: a capability that mapped to
        // the wrong wire value would hand a caller a permission it was
        // never granted, and nothing else in the crate compares the
        // two lists.
        for held in StoreCapability::ALL {
            assert_eq!(capability_from_wire(capability(held)), Some(held));
        }
    }

    #[test]
    fn a_capability_this_build_cannot_name_is_not_read_as_a_permission() {
        assert_eq!(capability_from_wire(Capability::Unspecified), None);
    }

    #[test]
    fn an_address_survives_the_round_trip_with_its_octets_in_order() {
        // The case a byte-swapped conversion gets wrong: these two
        // differ only in the order of their octets, so a conversion
        // that reversed them would still round-trip and would still be
        // answering about the wrong address.
        let low = Ipv4Addr::new(10, 0, 0, 1);
        let reversed = Ipv4Addr::new(1, 0, 0, 10);

        assert_eq!(address_from_wire(address(low)), low);
        assert_eq!(address_from_wire(address(reversed)), reversed);
        assert_ne!(address(low), address(reversed));
        assert_eq!(address(Ipv4Addr::new(10, 0, 0, 1)), 0x0a00_0001);
    }
}
