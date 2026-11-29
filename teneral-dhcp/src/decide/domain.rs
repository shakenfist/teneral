//! Which domain name a network's zones give an answer.
//!
//! A client that is told it is called `laptop` and nothing else cannot
//! form a name anybody can look up. Once a network publishes a zone
//! there is a non-invented source for the suffix to go with the label,
//! which is what option 15 carries -- so the question this module
//! answers is which of a network's zones that is.
//!
//! The answer is "the only one, if there is only one". A network
//! publishing several zones carries no option 15, because a server
//! that picked one of two suffixes would answer differently depending
//! on the order the rows came back in, and answering inconsistently is
//! worse than not answering. That is the same ruling an interface
//! holding two addresses already gets.
//!
//! Note that this is deliberately *not* what the DNS front-end does
//! with several zones: there a label is published under every zone the
//! network has, because every one of them can be answered. Here only
//! one suffix can be sent, so more than one is a refusal to choose
//! rather than a choice.
//!
//! # Why it carries the suffix rather than a count
//!
//! [`DomainChoice`] holds the name where there is one, so a caller
//! cannot go on to send a suffix this judgement did not approve. The
//! two refusals are separate variants because they are different
//! diagnoses -- nothing configured, against too much configured -- and
//! the startup line says which.

use teneral_store::Zone;

use crate::wire::DomainName;

/// Which suffix an answer in this network carries, or why none does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DomainChoice {
    /// The network publishes exactly one zone, and this is its suffix.
    TheOnlyZone(DomainName),
    /// The network publishes no zones, so there is no suffix to send.
    NoZone,
    /// The network publishes this many zones, so choosing one would be
    /// answering out of row order.
    SeveralZones(usize),
}

impl DomainChoice {
    /// The suffix to put in an answer, where there is one.
    pub fn domain(&self) -> Option<DomainName> {
        match self {
            DomainChoice::TheOnlyZone(domain) => Some(domain.clone()),
            DomainChoice::NoZone | DomainChoice::SeveralZones(_) => None,
        }
    }
}

/// Read `zones` as the domain name an answer from that network
/// carries.
///
/// A suffix the option's length byte cannot describe is
/// [`DomainChoice::NoZone`] rather than a refusal, because a client
/// with no domain still has an address and a zone that long is one the
/// store does not accept in any case.
pub fn domain_choice(zones: &[Zone]) -> DomainChoice {
    match zones {
        [] => DomainChoice::NoZone,
        [only] => match DomainName::new(&only.suffix) {
            Some(domain) => DomainChoice::TheOnlyZone(domain),
            None => DomainChoice::NoZone,
        },
        several => DomainChoice::SeveralZones(several.len()),
    }
}

impl std::fmt::Display for DomainChoice {
    /// What the startup line says, once per network rather than once
    /// per packet.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DomainChoice::TheOnlyZone(domain) => {
                write!(f, "domain name {:?}", domain.as_str())
            }
            DomainChoice::NoZone => write!(f, "no domain name, this network publishing no zone"),
            DomainChoice::SeveralZones(count) => write!(
                f,
                "no domain name, this network publishing {count} zones and one suffix being all \
                 an answer can carry"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use teneral_store::Cursor;

    use super::*;

    /// A zone row as the store hands one over.
    fn zone(network: &str, suffix: &str) -> Zone {
        Zone {
            network: network.to_owned(),
            suffix: suffix.to_owned(),
            ttl_seconds: 600,
            cursor: Cursor::presented("a-test", 1),
            written_by: "a test".to_owned(),
        }
    }

    #[test]
    fn one_zone_in_each_of_two_networks_gives_each_its_own_suffix() {
        // Two networks, because the whole question is per network: a
        // judgement that read a zone list without the network it
        // belongs to would answer one network's clients with the
        // other's domain.
        let alpha = [zone("alpha", "alpha.lan")];
        let beta = [zone("beta", "beta.lan")];

        assert_eq!(
            domain_choice(&alpha)
                .domain()
                .map(|name| name.as_str().to_owned()),
            Some("alpha.lan".to_owned())
        );
        assert_eq!(
            domain_choice(&beta)
                .domain()
                .map(|name| name.as_str().to_owned()),
            Some("beta.lan".to_owned())
        );
    }

    #[test]
    fn a_network_with_no_zone_carries_no_domain_name() {
        assert_eq!(domain_choice(&[]), DomainChoice::NoZone);
        assert_eq!(domain_choice(&[]).domain(), None);
    }

    #[test]
    fn a_network_with_two_zones_refuses_to_choose_between_them() {
        // Not the first row and not the shortest suffix: either would
        // make what a client is told depend on the order the engine
        // returned the rows in.
        let zones = [zone("alpha", "lan"), zone("alpha", "guest.lan")];

        assert_eq!(domain_choice(&zones), DomainChoice::SeveralZones(2));
        assert_eq!(domain_choice(&zones).domain(), None);
    }

    #[test]
    fn the_startup_line_says_which_refusal_it_is() {
        assert!(
            domain_choice(&[])
                .to_string()
                .contains("publishing no zone")
        );
        let zones = [zone("alpha", "lan"), zone("alpha", "guest.lan")];
        assert!(
            domain_choice(&zones)
                .to_string()
                .contains("publishing 2 zones")
        );
        let one = [zone("alpha", "lan")];
        assert_eq!(domain_choice(&one).to_string(), "domain name \"lan\"");
    }

    #[test]
    fn a_suffix_the_option_cannot_carry_is_no_domain_rather_than_a_refusal() {
        // Longer than the length byte can describe. The store refuses a
        // suffix this long, so this is the bound being honest rather
        // than a case an operator can produce -- and a client with no
        // domain still has its address.
        let label = "a".repeat(63);
        let long = [zone("alpha", &[label.as_str(); 5].join("."))];

        assert_eq!(domain_choice(&long), DomainChoice::NoZone);
    }

    #[test]
    fn the_only_zone_is_carried_as_the_name_itself() {
        let one = [zone("alpha", "lan")];

        assert_eq!(
            domain_choice(&one),
            DomainChoice::TheOnlyZone(DomainName::new("lan").expect("a suffix that fits"))
        );
    }
}
