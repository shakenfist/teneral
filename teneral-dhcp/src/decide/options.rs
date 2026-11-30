//! What a network configured, as an answer can carry it.
//!
//! The store holds an option's value parsed into what its code means
//! -- a list of addresses, a list of names, a list of routes -- and
//! the wire layer holds it encoded, with the length byte that
//! describes it. This is the translation between them, and it is in
//! this layer for the reason [`crate::decide::domain_choice`] is: the
//! wire layer reads no store and the store knows nothing about an
//! option's position in a reply, so the step that turns a row into
//! bytes belongs to the layer that already holds both.
//!
//! # What a value this layer cannot encode costs
//!
//! The option, and not the answer. The store parses every configured
//! value on the way in and refuses what could not be written -- a
//! label past sixty-three octets, a prefix length past thirty-two, a
//! destination carrying bits its prefix does not make significant, a
//! value longer than an option's length byte can describe -- so a row
//! an operator wrote cannot reach the refusals below. They are here
//! because this is the layer that would otherwise have to panic or to
//! guess: a row that arrived around the API is dropped from the answer
//! rather than taking the answer with it, which is the same ruling the
//! parser makes about an option whose value will not decode and the
//! one a suffix too long for option 15 already gets.
//!
//! What it does not cost is silence. Each drop is a
//! [`Note::OptionNotWritable`] on the answer, which is the outbound
//! half of the note an inbound option whose value would not decode
//! already gets: a client answered with an option missing and nothing
//! anywhere saying so is the silently wrong answer this front-end
//! exists to prevent.

use teneral_store::{DhcpOption, DhcpOptionValue};

use crate::decide::outcome::Note;
use crate::wire::{ConfiguredOption, Route};

/// Read `options` as the option values an answer in that network
/// carries, recording each row the wire could not carry.
///
/// The order is not this function's business and is deliberately not
/// preserved as a promise: the wire layer puts a configured option
/// where it goes, and the rows arrive in the order the store's key
/// holds them.
pub fn configured_options(options: &[DhcpOption], notes: &mut Vec<Note>) -> Vec<ConfiguredOption> {
    let mut carried = Vec::with_capacity(options.len());
    for option in options {
        match encoded(option) {
            Ok(encoded) => carried.push(encoded),
            Err(detail) => notes.push(Note::OptionNotWritable {
                code: option.code.number(),
                detail,
            }),
        }
    }

    carried
}

/// One row, encoded, or what about it this layer could not write.
fn encoded(option: &DhcpOption) -> Result<ConfiguredOption, String> {
    let code = option.code.number();

    match &option.value {
        DhcpOptionValue::Addresses(addresses) => ConfiguredOption::addresses(code, addresses)
            .ok_or_else(|| {
                format!(
                    "{} addresses is not a value one option's length octet can describe",
                    addresses.len()
                )
            }),
        DhcpOptionValue::Names(names) => ConfiguredOption::names(code, names).ok_or_else(|| {
            format!(
                "{} names either hold a label this layer cannot write or do not fit in one \
                 option's value",
                names.len()
            )
        }),
        DhcpOptionValue::Routes(routes) => {
            let mut carried = Vec::with_capacity(routes.len());
            for route in routes {
                carried.push(
                    Route::new(route.prefix_length, route.destination, route.router)
                        .map_err(|why| why.to_string())?,
                );
            }

            ConfiguredOption::routes(code, &carried).ok_or_else(|| {
                format!(
                    "{} routes is not a value one option's length octet can describe",
                    carried.len()
                )
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use teneral_store::{ClasslessRoute, Cursor, DhcpOptionCode};

    use super::*;

    /// A row as the store hands one over.
    fn row(code: DhcpOptionCode, value: DhcpOptionValue) -> DhcpOption {
        DhcpOption {
            network: "alpha".to_owned(),
            code,
            value,
            cursor: Cursor::presented("a-test", 1),
            written_by: "a test".to_owned(),
        }
    }

    #[test]
    fn a_list_of_addresses_becomes_four_octets_each() {
        let rows = [row(
            DhcpOptionCode::NtpServer,
            DhcpOptionValue::Addresses(vec![
                Ipv4Addr::new(192, 168, 1, 8),
                Ipv4Addr::new(192, 168, 1, 3),
            ]),
        )];

        let encoded = configured_options(&rows, &mut Vec::new());

        assert_eq!(encoded.len(), 1);
        assert_eq!(encoded[0].code(), 42);
        assert_eq!(encoded[0].value_len(), 8);
    }

    #[test]
    fn a_route_whose_prefix_is_zero_becomes_five_octets() {
        let rows = [row(
            DhcpOptionCode::ClasslessStaticRoute,
            DhcpOptionValue::Routes(vec![ClasslessRoute {
                prefix_length: 0,
                destination: Ipv4Addr::UNSPECIFIED,
                router: Ipv4Addr::new(192, 168, 1, 3),
            }]),
        )];

        let encoded = configured_options(&rows, &mut Vec::new());

        assert_eq!(encoded.len(), 1);
        assert_eq!(encoded[0].value_len(), 5);
    }

    #[test]
    fn a_search_list_is_no_longer_than_the_store_measured_it() {
        // The obligation the store's own bound leaves behind, in one
        // direction: it refuses a value above 255 octets measured
        // without compression, so what this writes must be no longer
        // than that and may be shorter.
        let value = DhcpOptionValue::Names(vec![
            "home.stillhq.com".to_owned(),
            "stillhq.com".to_owned(),
        ]);
        let measured = value.encoded_len();
        let rows = [row(DhcpOptionCode::DomainSearch, value)];

        let encoded = configured_options(&rows, &mut Vec::new());

        assert_eq!(measured, 31, "two names written out in full");
        assert_eq!(encoded.len(), 1);
        assert!(
            encoded[0].value_len() <= measured,
            "a compressing encoder writes no more than the uncompressed bound: {} against {}",
            encoded[0].value_len(),
            measured
        );
        assert_eq!(encoded[0].value_len(), 20, "and here it writes less");
    }

    #[test]
    fn no_shape_of_search_list_is_written_longer_than_the_store_measured_it() {
        // The same obligation as above, over the shapes compression
        // behaves differently on rather than over the one list a
        // household configures: names sharing nothing, names sharing
        // a suffix, a single label, and enough names that the
        // pointers outnumber the labels. The store measures the
        // uncompressed length because that is the bound it can state
        // without knowing what this layer will do; what this layer
        // writes may be shorter and may never be longer, and for two
        // names sharing a suffix the measurement and the output are
        // different numbers, which is what makes the direction worth
        // asserting.
        let shapes: Vec<Vec<String>> = vec![
            vec!["home.stillhq.com".to_owned()],
            vec!["lan".to_owned()],
            vec!["one.example.org".to_owned(), "two.example.net".to_owned()],
            vec![
                "example.org".to_owned(),
                "a.example.org".to_owned(),
                "b.a.example.org".to_owned(),
            ],
            (0..8).map(|index| format!("h{index}.lan")).collect(),
        ];

        for names in shapes {
            let value = DhcpOptionValue::Names(names.clone());
            let measured = value.encoded_len();
            let rows = [row(DhcpOptionCode::DomainSearch, value)];

            let encoded = configured_options(&rows, &mut Vec::new());

            assert_eq!(encoded.len(), 1, "{names:?} was not written at all");
            assert!(
                encoded[0].value_len() <= measured,
                "{names:?}: {} written against {measured} measured without compression",
                encoded[0].value_len()
            );
        }
    }

    #[test]
    fn a_row_this_layer_cannot_encode_costs_the_option_and_not_the_answer() {
        // Neither row is one the store would hold: it refuses a label
        // of no octets and a destination carrying bits its prefix does
        // not make significant. Both are dropped and the third row is
        // still answered with.
        let rows = [
            row(
                DhcpOptionCode::DomainSearch,
                DhcpOptionValue::Names(vec!["a..example".to_owned()]),
            ),
            row(
                DhcpOptionCode::ClasslessStaticRoute,
                DhcpOptionValue::Routes(vec![ClasslessRoute {
                    prefix_length: 8,
                    destination: Ipv4Addr::new(10, 0, 0, 1),
                    router: Ipv4Addr::new(10, 0, 0, 254),
                }]),
            ),
            row(
                DhcpOptionCode::TimeServer,
                DhcpOptionValue::Addresses(vec![Ipv4Addr::new(10, 0, 0, 253)]),
            ),
        ];

        let mut notes = Vec::new();
        let encoded = configured_options(&rows, &mut notes);

        assert_eq!(
            encoded
                .iter()
                .map(ConfiguredOption::code)
                .collect::<Vec<u8>>(),
            vec![4]
        );

        // And each drop is reported, naming the code and what about
        // the value could not be written. An option left out of an
        // answer with nothing anywhere saying so is the failure this
        // front-end exists to prevent -- and it is the one the
        // reference implementation was measured committing with a log
        // line of its own and nothing on the wire.
        assert_eq!(
            notes
                .iter()
                .map(|note| match note {
                    Note::OptionNotWritable { code, .. } => *code,
                    other => panic!("an unexpected note: {other}"),
                })
                .collect::<Vec<u8>>(),
            vec![119, 121]
        );
        let lines: Vec<String> = notes.iter().map(Note::to_string).collect();
        assert!(
            lines[0].contains("label this layer cannot write"),
            "{}",
            lines[0]
        );
        assert!(
            lines[1].contains("does not make significant"),
            "{}",
            lines[1]
        );
    }
}
