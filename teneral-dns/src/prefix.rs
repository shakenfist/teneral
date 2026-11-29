//! The prefix a served interface carries, and the reverse name space
//! it decides.
//!
//! A reverse query is the one question this front-end answers that is
//! not about a zone an operator created. What makes it answerable is
//! the interface the datagram arrived on: an interface has an address
//! and a mask, so the daemon knows which addresses are the ones it
//! serves without anybody configuring a reverse zone. That is the same
//! relationship the DHCPv4 front-end has with an interface's address --
//! read from the kernel per socket rather than held as state -- and the
//! consequence here is the same: nothing in the store says which
//! addresses are ours, so nothing in the store can be wrong about it.
//!
//! # Why this type exists rather than a pair of arguments
//!
//! The two questions asked of a prefix are "is this address one of
//! ours" and "which reverse zone covers it", and they have to agree. A
//! handler that took an address and a length and answered the first
//! itself, while a catalog answered the second, would be two
//! derivations of one fact -- and the failure would be a reverse zone
//! registered for one range answering authoritatively about another.

use std::net::Ipv4Addr;

use hickory_server::proto::rr::{LowerName, Name};

use crate::error::{Error, Result};

/// The suffix every IPv4 reverse name ends in.
const ARPA: &str = "in-addr.arpa";

/// How many labels an IPv4 reverse name has: four octets, `in-addr`
/// and `arpa`.
const REVERSE_LABELS: usize = 6;

/// The shortest prefix a served interface may carry.
///
/// Eight bits, because the reverse zone derived from anything shorter
/// would be `in-addr.arpa` itself -- the whole IPv4 reverse name space,
/// claimed authoritatively by one interface. An interface configured
/// that way is a misconfiguration worth a refusal rather than a
/// behaviour worth implementing.
const SHORTEST_PREFIX: u8 = 8;

/// The addresses one served interface's network reaches directly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Prefix {
    /// The network address, with every host bit cleared.
    network: Ipv4Addr,
    /// How many leading bits the mask covers.
    length: u8,
}

impl Prefix {
    /// The prefix an interface holding `address` with `length` bits of
    /// mask covers.
    ///
    /// The host bits are cleared on the way in, so a prefix built from
    /// the interface's own address and one built from the network
    /// address are the same value. A length of nought to seven bits is
    /// refused, and so is one above thirty-two: see [`SHORTEST_PREFIX`].
    pub fn new(address: Ipv4Addr, length: u8) -> Result<Self> {
        if !(SHORTEST_PREFIX..=32).contains(&length) {
            return Err(Error::Prefix {
                address,
                length,
                detail: format!(
                    "a served interface's prefix is between {SHORTEST_PREFIX} and 32 bits, and \
                     anything shorter would make this interface the authority for the whole of \
                     {ARPA}"
                ),
            });
        }

        // `checked_shr` rather than a shift, because shifting a 32-bit
        // value by 32 is undefined in C and a panic in debug Rust, and
        // a /0 would do exactly that. It cannot arrive here after the
        // test above; it is written this way so that a later change to
        // the bound cannot turn into a panic in every network at once.
        let mask = u32::MAX
            .checked_shl(u32::from(32 - length))
            .unwrap_or(u32::MAX);

        Ok(Self {
            network: Ipv4Addr::from(address.to_bits() & mask),
            length,
        })
    }

    /// Whether `address` is one of the addresses this interface serves.
    pub fn contains(&self, address: Ipv4Addr) -> bool {
        let shift = u32::from(32 - self.length);
        let mask = u32::MAX.checked_shl(shift).unwrap_or(u32::MAX);

        address.to_bits() & mask == self.network.to_bits()
    }

    /// The network address, every host bit cleared.
    pub fn network(&self) -> Ipv4Addr {
        self.network
    }

    /// How many leading bits the mask covers.
    pub fn length(&self) -> u8 {
        self.length
    }

    /// The reverse zone this prefix is answered under.
    ///
    /// A reverse name has one label per octet, so a zone can only be cut
    /// at an octet boundary: the zone for a /24 is three octets of the
    /// prefix, and the zone for a /25 is the same three, because there
    /// is no shorter name that covers half of one. So a prefix that is
    /// not octet-aligned is answered under the zone that *encloses* it,
    /// and every address in that zone is answered authoritatively --
    /// including the ones outside the interface's own prefix.
    ///
    /// That is deliberately more than the prefix, and the alternative is
    /// worse. The addresses in the enclosing zone that are not ours are,
    /// by construction, the rest of an address plan somebody cut a
    /// prefix out of; forwarding a reverse query for one of them would
    /// tell an upstream resolver which addresses on this link are in
    /// use, which is the leak this handler exists to close. Answering
    /// that the name does not exist is the conservative half of that
    /// trade and the half that cannot leak.
    pub fn reverse_zone(&self) -> Result<LowerName> {
        let octets = self.network.octets();
        // How many leading octets the mask covers completely. A /25
        // covers three, the same as a /24: the fourth octet is split, so
        // no label can stand for it.
        let covered = usize::from(self.length / 8);

        let mut name = String::with_capacity(ARPA.len() + 16);
        for octet in octets.iter().take(covered).rev() {
            name.push_str(&octet.to_string());
            name.push('.');
        }
        name.push_str(ARPA);
        name.push('.');

        let parsed: Name = name.parse().map_err(|error| Error::Prefix {
            address: self.network,
            length: self.length,
            detail: format!("its reverse zone is not a name: {error}"),
        })?;

        Ok(LowerName::new(&parsed))
    }
}

/// The address a reverse name asks about, if it asks about one.
///
/// `5.0.0.10.in-addr.arpa` is `10.0.0.5`. Anything else is nothing:
/// a name with the wrong number of labels, a label that is not an
/// octet, and a label that is an octet written a second way -- `010`
/// -- are all refused, the last because two spellings of one address
/// would be two names for one fact and only one of them is the name a
/// resolver derives.
///
/// Nothing here is an error. The name arrived in a packet from a
/// stranger, so a name that is not an address is a name this zone does
/// not hold, which is an answer.
pub(crate) fn address_of(name: &LowerName) -> Option<Ipv4Addr> {
    let text = Name::from(name.clone()).to_ascii();
    let labels: Vec<&str> = text.trim_end_matches('.').split('.').collect();

    if labels.len() != REVERSE_LABELS {
        return None;
    }
    if labels[4] != "in-addr" || labels[5] != "arpa" {
        return None;
    }

    let mut octets = [0_u8; 4];
    for (index, label) in labels[..4].iter().enumerate() {
        if label.len() > 1 && label.starts_with('0') {
            return None;
        }
        octets[3 - index] = label.parse::<u8>().ok()?;
    }

    Some(Ipv4Addr::from(octets))
}

/// Whether `address` is in a space no reverse query should leave the
/// box for.
///
/// Compiled only under test, and that is the design rather than dead
/// code. The rule itself is enforced by the *keys* a catalog registers
/// -- [`private_reverse_zones`] below -- because hickory routes a query
/// by walking labels off its name, so a handler that tested a predicate
/// would first have to be the entry for every reverse query, public
/// ones included. What this is, is the rule written a second way: a
/// predicate over addresses, which the test compares against the list
/// of zones, so a range added to one and forgotten in the other is a
/// failing test rather than a leak.
///
/// RFC 1918's three private ranges, RFC 6598's shared address space,
/// and RFC 3927's link-local range. A reverse query for one of these
/// can only be answered by whoever runs the network it is on, so asking
/// an upstream resolver about it tells that resolver about this
/// network's addressing and cannot produce an answer worth having.
///
/// Loopback, multicast and the rest are deliberately absent: each is a
/// range nothing on a served link is numbered out of, and a rule that
/// covered everything would be a rule nobody could check against a
/// measurement. This is the set the reference implementation's own
/// suppression was measured covering plus the two later ranges that
/// have the same property
/// (`dns-private-reverse-forwarded-unless-refused`).
#[cfg(test)]
fn is_private(address: Ipv4Addr) -> bool {
    address.is_private() || address.is_link_local() || is_shared(address)
}

/// Whether `address` is in RFC 6598's shared address space,
/// `100.64.0.0/10`.
///
/// Written out because the standard library's own predicate for it is
/// not stable, and it is two comparisons.
#[cfg(test)]
fn is_shared(address: Ipv4Addr) -> bool {
    let [first, second, ..] = address.octets();

    first == 100 && (64..=127).contains(&second)
}

/// Every reverse zone that covers a space [`is_private`] names.
///
/// One zone per label that can stand for the range: `10.in-addr.arpa`
/// for the whole of 10/8, sixteen zones for 172.16/12 because a /12
/// does not fall on a label boundary, sixty-four for 100.64/10 for the
/// same reason, and one each for 192.168/16 and 169.254/16.
///
/// Enumerated rather than tested for inside one handler at
/// `in-addr.arpa`, and the reason is the routing: hickory finds a zone
/// by walking labels off the query name, so a handler registered at
/// `in-addr.arpa` would be the entry for *every* reverse query, public
/// ones included, and would then have to decide what does not belong to
/// it. These keys make the catalog itself the rule, which is the same
/// mechanism that keeps one network's forward zone out of another's.
pub(crate) fn private_reverse_zones() -> Result<Vec<LowerName>> {
    let mut zones = Vec::with_capacity(83);

    zones.push(reverse_zone_of("10")?);
    zones.push(reverse_zone_of("168.192")?);
    zones.push(reverse_zone_of("254.169")?);
    for second in 16..=31 {
        zones.push(reverse_zone_of(&format!("{second}.172"))?);
    }
    for second in 64..=127 {
        zones.push(reverse_zone_of(&format!("{second}.100"))?);
    }

    Ok(zones)
}

/// One reverse zone, from its octets already in reverse order.
fn reverse_zone_of(reversed_octets: &str) -> Result<LowerName> {
    let text = format!("{reversed_octets}.{ARPA}.");
    let parsed: Name = text.parse().map_err(|error| Error::Suffix {
        suffix: text.clone(),
        detail: format!("{error}"),
    })?;

    Ok(LowerName::new(&parsed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_prefix_covers_its_own_addresses_and_no_others() {
        let prefix = Prefix::new(Ipv4Addr::new(10, 0, 0, 1), 24).expect("a /24");

        assert_eq!(prefix.network(), Ipv4Addr::new(10, 0, 0, 0));
        assert!(prefix.contains(Ipv4Addr::new(10, 0, 0, 255)));
        assert!(!prefix.contains(Ipv4Addr::new(10, 0, 1, 0)));

        // A /32 is one address, and a /8 is sixteen million.
        let single = Prefix::new(Ipv4Addr::new(192, 0, 2, 7), 32).expect("a /32");
        assert!(single.contains(Ipv4Addr::new(192, 0, 2, 7)));
        assert!(!single.contains(Ipv4Addr::new(192, 0, 2, 8)));

        let eight = Prefix::new(Ipv4Addr::new(10, 1, 2, 3), 8).expect("a /8");
        assert_eq!(eight.network(), Ipv4Addr::new(10, 0, 0, 0));
        assert!(eight.contains(Ipv4Addr::new(10, 255, 255, 255)));
        assert!(!eight.contains(Ipv4Addr::new(11, 0, 0, 1)));
    }

    #[test]
    fn a_prefix_shorter_than_an_octet_is_refused() {
        for length in [0_u8, 1, 7, 33, 255] {
            assert!(
                Prefix::new(Ipv4Addr::new(10, 0, 0, 1), length).is_err(),
                "a /{length} was accepted"
            );
        }
    }

    #[test]
    fn a_reverse_zone_is_cut_at_the_octet_that_encloses_the_prefix() {
        let cases = [
            (24_u8, "0.0.10.in-addr.arpa"),
            // Not octet-aligned, so the enclosing /24's zone.
            (25, "0.0.10.in-addr.arpa"),
            (16, "0.10.in-addr.arpa"),
            (8, "10.in-addr.arpa"),
            (32, "1.0.0.10.in-addr.arpa"),
        ];

        for (length, expected) in cases {
            let prefix = Prefix::new(Ipv4Addr::new(10, 0, 0, 1), length).expect("a prefix");
            let zone = prefix.reverse_zone().expect("a reverse zone");

            assert_eq!(
                Name::from(zone).to_ascii(),
                format!("{expected}."),
                "the zone of a /{length}"
            );
        }
    }

    #[test]
    fn a_reverse_name_decodes_to_an_address_or_to_nothing() {
        let name = |text: &str| {
            LowerName::new(&text.parse::<Name>().expect("a name in the test's own text"))
        };

        assert_eq!(
            address_of(&name("5.0.0.10.in-addr.arpa.")),
            Some(Ipv4Addr::new(10, 0, 0, 5))
        );

        // Everything a stranger can put in a query name instead.
        for hostile in [
            "0.0.10.in-addr.arpa.",
            "1.5.0.0.10.in-addr.arpa.",
            "256.0.0.10.in-addr.arpa.",
            "05.0.0.10.in-addr.arpa.",
            "x.0.0.10.in-addr.arpa.",
            "5.0.0.10.in-addr.example.",
            "printer.lan.",
        ] {
            assert_eq!(address_of(&name(hostile)), None, "{hostile}");
        }
    }

    #[test]
    fn the_private_spaces_are_the_ones_a_reverse_query_may_not_leave_for() {
        for private in [
            Ipv4Addr::new(10, 1, 2, 3),
            Ipv4Addr::new(172, 16, 0, 1),
            Ipv4Addr::new(172, 31, 255, 254),
            Ipv4Addr::new(192, 168, 1, 1),
            Ipv4Addr::new(169, 254, 1, 1),
            Ipv4Addr::new(100, 64, 0, 1),
            Ipv4Addr::new(100, 127, 255, 254),
        ] {
            assert!(is_private(private), "{private}");
        }

        for public in [
            Ipv4Addr::new(1, 1, 1, 1),
            Ipv4Addr::new(172, 15, 0, 1),
            Ipv4Addr::new(172, 32, 0, 1),
            Ipv4Addr::new(192, 167, 1, 1),
            Ipv4Addr::new(100, 63, 0, 1),
            Ipv4Addr::new(100, 128, 0, 1),
        ] {
            assert!(!is_private(public), "{public}");
        }
    }

    #[test]
    fn every_private_space_has_a_reverse_zone_covering_it() {
        let zones = private_reverse_zones().expect("the private reverse zones");

        // Three single zones, sixteen for a /12 and sixty-four for a
        // /10: the count is in the test because a range written with
        // the wrong bound is the way this list goes wrong.
        assert_eq!(zones.len(), 83);

        // And every address the predicate calls private falls inside
        // one of them, which is what makes the keys and the rule the
        // same rule.
        for private in [
            Ipv4Addr::new(10, 1, 2, 3),
            Ipv4Addr::new(172, 16, 0, 1),
            Ipv4Addr::new(172, 31, 255, 254),
            Ipv4Addr::new(192, 168, 1, 1),
            Ipv4Addr::new(169, 254, 1, 1),
            Ipv4Addr::new(100, 64, 0, 1),
            Ipv4Addr::new(100, 127, 255, 254),
        ] {
            let octets = private.octets();
            let asked = format!(
                "{}.{}.{}.{}.{ARPA}.",
                octets[3], octets[2], octets[1], octets[0]
            );
            let asked = LowerName::new(&asked.parse::<Name>().expect("a reverse name"));

            assert!(
                zones.iter().any(|zone| zone.zone_of(&asked)),
                "no private reverse zone covers {private}"
            );
        }

        // While a public address falls inside none of them, so a public
        // reverse query reaches the forwarder instead.
        let public = LowerName::new(
            &"1.1.1.1.in-addr.arpa."
                .parse::<Name>()
                .expect("a reverse name"),
        );
        assert!(!zones.iter().any(|zone| zone.zone_of(&public)));
    }
}
