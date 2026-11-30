//! What this layer does with a datagram it accepts, and with the
//! parameters of an answer.
//!
//! The malformed inputs are next door, in `malformed`. These are the
//! other half: that a request is read as the client sent it, and that
//! an answer carries the nine options that were measured, in the
//! order they were measured in, with the two derived times at the
//! measured fractions.

use std::net::Ipv4Addr;

use dhcproto::v4::{DhcpOption, Message, OptionCode};
use dhcproto::{Decodable, Decoder};

use crate::wire::test_support::{
    CLIENT_MAC, DISCOVER, Datagram, INFORM, LEASE_SECONDS, OFFERED_ADDRESS, PREFIX_LENGTH, REQUEST,
    SERVER_ADDRESS, TRANSACTION, option, option_codes, option_value, options,
};
use crate::wire::{
    Answer, AnswerKind, ClientName, ConfiguredOption, DomainName, Error, LeaseSeconds,
    NetworkFacts, Request, RequestKind, Route, ServerFacts, parse,
};

/// The nine options a client that asked for nothing was observed to
/// receive, in the order it received them.
const MEASURED_ORDER: [u8; 9] = [53, 54, 51, 58, 59, 1, 28, 3, 6];

/// The suffix of the one zone the network these tests answer for
/// publishes, as option 15 carries it.
fn domain() -> DomainName {
    DomainName::new("n1.lab").expect("a suffix that fits in the option")
}

/// The interface a request arrived on, as every test here sees it.
fn server() -> ServerFacts {
    ServerFacts::new(SERVER_ADDRESS, PREFIX_LENGTH).expect("a /24 is a prefix")
}

/// The lease time every test here hands out.
fn lease() -> LeaseSeconds {
    LeaseSeconds::new(LEASE_SECONDS).expect("twelve hours is a lease")
}

/// A network that publishes no zone and configures no option value,
/// which is what every answer below was measured against before an
/// operator could configure one.
fn nothing_configured() -> NetworkFacts {
    NetworkFacts::none()
}

/// A network that publishes exactly one zone and configures no option
/// value.
fn one_zone() -> NetworkFacts {
    NetworkFacts::new(Some(domain()), Vec::new())
}

/// A network that publishes one zone and configures these options.
fn configuring(options: Vec<ConfiguredOption>) -> NetworkFacts {
    NetworkFacts::new(Some(domain()), options)
}

/// A DISCOVER, parsed.
fn discover() -> Request {
    parse(&Datagram::discover().bytes()).expect("a DISCOVER parses")
}

/// An INFORM from a client that already holds an address, parsed.
fn inform() -> Request {
    let mut datagram = Datagram::discover();
    datagram.client_address = Ipv4Addr::new(10, 0, 0, 77);
    datagram.options = options(&[option(53, &[INFORM])]);

    parse(&datagram.bytes()).expect("an INFORM parses")
}

#[test]
fn a_discover_parses_into_the_fields_the_client_presented() {
    let request = discover();

    assert_eq!(request.kind, RequestKind::Discover);
    assert_eq!(request.transaction, TRANSACTION);
    assert!(!request.broadcast);
    assert_eq!(request.hardware_type, 1);
    assert_eq!(request.hardware_address, CLIENT_MAC.to_vec());
    assert_eq!(request.client_address, Ipv4Addr::UNSPECIFIED);
    assert_eq!(request.relay_address, Ipv4Addr::UNSPECIFIED);
    assert_eq!(request.requested_address, None);
    assert_eq!(request.server_identifier, None);
    assert_eq!(
        request.client_identifier,
        Some(vec![0x01, 0x52, 0x54, 0x00, 0xaa, 0xbb, 0xcc])
    );
    assert_eq!(request.hostname, None);
    assert_eq!(
        request.not_understood,
        vec![],
        "a well-formed request drops nothing"
    );
}

#[test]
fn a_request_that_names_a_server_and_an_address_carries_both() {
    let mut datagram = Datagram::discover();
    datagram.options = options(&[
        option(53, &[REQUEST]),
        option(50, &OFFERED_ADDRESS.octets()),
        option(54, &SERVER_ADDRESS.octets()),
        option(12, b"till-3"),
    ]);

    let request = parse(&datagram.bytes()).expect("a REQUEST parses");

    assert_eq!(request.kind, RequestKind::Request);
    assert_eq!(request.requested_address, Some(OFFERED_ADDRESS));
    assert_eq!(request.server_identifier, Some(SERVER_ADDRESS));
    assert_eq!(request.hostname, Some("till-3".to_string()));
}

#[test]
fn the_two_class_options_are_carried_as_the_bytes_they_arrived_as() {
    // Not as text, which is what the layer above turns them into when
    // they are text at all. An option whose bytes are not UTF-8 comes
    // from a real client, and reading it here would decide on that
    // layer's behalf what such a client presents.
    let mut datagram = Datagram::discover();
    datagram.options = options(&[
        option(53, &[DISCOVER]),
        option(77, b"tills"),
        option(60, &[0x66, 0x77, 0xff]),
    ]);

    let request = parse(&datagram.bytes()).expect("a DISCOVER with two classes parses");

    assert_eq!(request.user_class, Some(b"tills".to_vec()));
    assert_eq!(request.vendor_class, Some(vec![0x66, 0x77, 0xff]));
    assert_eq!(request.not_understood, vec![]);
}

#[test]
fn a_relay_address_is_carried_rather_than_refused() {
    // The layer above drops a relayed request and logs the address it
    // came through, which it cannot do if the parse threw it away.
    let mut datagram = Datagram::discover();
    datagram.relay_address = Ipv4Addr::new(10, 0, 0, 254);

    let request = parse(&datagram.bytes()).expect("a relayed DISCOVER still parses");

    assert_eq!(request.relay_address, Ipv4Addr::new(10, 0, 0, 254));
}

#[test]
fn a_hardware_address_is_read_to_the_length_the_client_declared() {
    // `chaddr` is sixteen octets and this client's address is six, so
    // the ten that follow it are padding and not part of the address.
    let request = discover();

    assert_eq!(request.hardware_address.len(), 6);
}

#[test]
fn an_offer_carries_the_nine_options_in_the_order_they_were_measured() {
    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        nothing_configured(),
    )
    .encode();

    assert_eq!(option_codes(&frame), MEASURED_ORDER.to_vec());
}

#[test]
fn an_acknowledgement_carries_the_same_nine_as_an_offer() {
    let frame = Answer::acknowledge(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        nothing_configured(),
        None,
    )
    .encode();

    assert_eq!(option_codes(&frame), MEASURED_ORDER.to_vec());
    assert_eq!(
        option_value(&frame, 53),
        Some(vec![5]),
        "an acknowledgement is message type 5"
    );
}

#[test]
fn an_offer_carries_the_domain_name_tenth_immediately_after_the_nameserver() {
    // The position is measured and not chosen: option 15 comes tenth,
    // immediately after option 6, which makes the measured nine ten
    // where a domain exists (`dns-domain-name-option-position`). The
    // order is read out of the encoded bytes rather than from the
    // builder's inputs, because the bytes are what a client reads.
    let frame = Answer::offer(&discover(), server(), OFFERED_ADDRESS, lease(), one_zone()).encode();

    let mut expected = MEASURED_ORDER.to_vec();
    expected.push(15);
    assert_eq!(option_codes(&frame), expected);
    assert_eq!(option_value(&frame, 15), Some(b"n1.lab".to_vec()));

    // The list above is read by walking the option records in the
    // order the bytes carry them, so option 15 following option 6 in
    // it *is* the adjacency: there is no record between them.
    assert_eq!(
        expected.windows(2).find(|pair| pair[0] == 6),
        Some([6, 15].as_slice())
    );
}

#[test]
fn an_acknowledgement_carries_the_domain_tenth_and_the_clients_name_eleventh() {
    // Both, in the order the reference implementation was measured
    // emitting them: option 15 after option 6, and option 12 after
    // option 15 (`dns-domain-name-option-position`). An answer that
    // put the client's own name before the domain would be eleven
    // options in a different order from the one that was measured.
    let name = ClientName::new("kettle").expect("a label");
    let frame = Answer::acknowledge(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        one_zone(),
        Some(name),
    )
    .encode();

    let mut expected = MEASURED_ORDER.to_vec();
    expected.push(15);
    expected.push(12);
    assert_eq!(option_codes(&frame), expected);
    assert_eq!(option_value(&frame, 15), Some(b"n1.lab".to_vec()));
    assert_eq!(option_value(&frame, 12), Some(b"kettle".to_vec()));
}

#[test]
fn a_network_with_no_single_zone_carries_no_domain_name_at_all() {
    // Nothing where the network publishes no zone, and nothing where
    // it publishes several -- which this layer sees as the same thing,
    // the judgement that one suffix is all an answer can carry being
    // made above it. What matters here is that the absence is the
    // measured nine rather than an empty option 15, which a client
    // would read as a domain of no length.
    let offer = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        nothing_configured(),
    )
    .encode();

    assert_eq!(option_codes(&offer), MEASURED_ORDER.to_vec());
    assert_eq!(option_value(&offer, 15), None);
}

#[test]
fn an_answer_to_an_inform_carries_the_domain_after_the_nameserver_too() {
    // Teneral's own reading rather than a measured one: an INFORM asks
    // for exactly the configuration an answer derives, and the suffix
    // is derived the same way as the mask and the router it already
    // carries. The position is the measured one.
    let frame = Answer::inform(&inform(), server(), one_zone()).encode();

    assert_eq!(option_codes(&frame), vec![53, 54, 1, 28, 3, 6, 15]);
    assert_eq!(option_value(&frame, 15), Some(b"n1.lab".to_vec()));
}

#[test]
fn a_refusal_carries_no_domain_name_however_the_network_is_configured() {
    // A refusal takes no suffix at all, which is the constructor
    // saying what the bytes say: an answer that described a domain
    // while refusing the client an address would be describing a
    // network the client is being told it is not on.
    let frame = Answer::refuse(&discover(), server()).encode();

    assert_eq!(option_codes(&frame), vec![53, 54]);
    assert_eq!(option_value(&frame, 15), None);
}

#[test]
fn a_suffix_the_options_length_octet_could_not_describe_is_not_sent() {
    // The width of the field, which is this layer's to refuse: what a
    // zone may be called is the store's rule, and this is the bound a
    // length octet can carry. Nothing rather than an error, because a
    // suffix that will not fit costs the client the option and not the
    // answer.
    assert_eq!(DomainName::new(""), None);
    assert!(DomainName::new(&"a".repeat(255)).is_some());
    assert_eq!(DomainName::new(&"a".repeat(256)), None);
}

/// The octets RFC 1542 section 2.1 requires a BOOTP message to fill.
const BOOTP_MINIMUM: usize = 300;

/// Where the options area of an encoded reply ends.
///
/// The last octet that is not zero, which is the end option: the
/// padding after it is zero octets and nothing before it can be last.
/// Searching for the first `0xff` instead finds the subnet mask's
/// value, which is how the first version of these tests failed.
fn terminator(frame: &[u8]) -> usize {
    let at = frame
        .iter()
        .rposition(|octet| *octet != 0)
        .expect("an encoded reply is not all zeroes");

    assert_eq!(
        frame.get(at),
        Some(&255_u8),
        "the last octet that is not padding is the end option"
    );
    at
}

#[test]
fn a_refusal_is_padded_out_to_the_bootp_minimum() {
    // Three options and a terminator come to 250 octets, and a
    // receiver implementing RFC 1542 section 2.1's length check is
    // told to discard anything shorter than 300 -- silently, which is
    // why not padding is the kind of defect nobody sees for hours.
    let frame = Answer::refuse(&discover(), server()).encode();

    assert_eq!(frame.len(), BOOTP_MINIMUM);
    assert_eq!(
        option_codes(&frame),
        vec![53, 54],
        "padding is not an option and must not read as one"
    );
    assert_eq!(
        terminator(&frame),
        249,
        "two options end the message at 250 octets, so fifty of padding follow"
    );
}

#[test]
fn the_minimum_is_a_floor_and_never_a_ceiling() {
    // Section 2.1's own NOTE requires a receiver to accept a message
    // longer than the minimum, so the padding is a shortfall and not a
    // size. No answer this layer builds overruns -- nine options is
    // the largest and comes to 292 octets -- so what is asserted is
    // the property that makes an overrun safe: the message is as long
    // as its own content or the minimum, whichever is more, and every
    // option record survives.
    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        nothing_configured(),
    )
    .encode();
    let content = terminator(&frame) + 1;

    assert_eq!(option_codes(&frame), MEASURED_ORDER.to_vec());
    assert_eq!(frame.len(), content.max(BOOTP_MINIMUM));
    assert_eq!(
        content, 292,
        "nine options come to 292 octets, which is inside the minimum"
    );
    assert_eq!(
        frame.get(content..),
        Some([0_u8; 8].as_slice()),
        "so eight octets of padding bring it up, and no option record was dropped"
    );
}

#[test]
fn the_padding_is_zero_octets_after_the_end_option_and_not_before_it() {
    let frame = Answer::inform(&inform(), server(), nothing_configured()).encode();
    let at = terminator(&frame);

    assert_eq!(frame.len(), BOOTP_MINIMUM);
    assert_eq!(
        option_codes(&frame),
        vec![53, 54, 1, 28, 3, 6],
        "the six options are before the terminator, and the padding reads as none"
    );
    assert_eq!(
        at,
        frame.len() - 27,
        "six options end the message twenty-six octets short of the minimum, so the \
         padding is that long and sits past the terminator rather than between the options"
    );
    assert!(
        frame
            .get(at + 1..)
            .is_some_and(|rest| !rest.is_empty() && rest.iter().all(|octet| *octet == 0)),
        "and everything after the terminator is a zero octet"
    );
}

#[test]
fn a_refusal_carries_the_message_type_and_the_server_and_nothing_else() {
    // A refusal that carried a mask and a router would be describing
    // the network the client is being told it is not on.
    let frame = Answer::refuse(&discover(), server()).encode();

    assert_eq!(option_codes(&frame), vec![53, 54]);
    assert_eq!(option_value(&frame, 53), Some(vec![6]));
    assert_eq!(
        option_value(&frame, 54),
        Some(SERVER_ADDRESS.octets().to_vec())
    );
}

#[test]
fn an_answer_to_an_inform_carries_the_configuration_and_no_lease() {
    let mut datagram = Datagram::discover();
    datagram.client_address = Ipv4Addr::new(10, 0, 0, 77);
    datagram.options = options(&[option(53, &[INFORM])]);
    let request = parse(&datagram.bytes()).expect("an INFORM parses");

    let frame = Answer::inform(&request, server(), nothing_configured()).encode();

    assert_eq!(option_codes(&frame), vec![53, 54, 1, 28, 3, 6]);
    assert_eq!(
        yiaddr(&frame),
        Ipv4Addr::UNSPECIFIED,
        "an INFORM is answered with no address, the client having one"
    );
}

#[test]
fn the_renewal_and_rebinding_times_are_half_and_seven_eighths_of_the_lease() {
    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        nothing_configured(),
    )
    .encode();

    assert_eq!(
        option_value(&frame, 51),
        Some(43200_u32.to_be_bytes().to_vec())
    );
    assert_eq!(
        option_value(&frame, 58),
        Some(21600_u32.to_be_bytes().to_vec())
    );
    assert_eq!(
        option_value(&frame, 59),
        Some(37800_u32.to_be_bytes().to_vec())
    );
}

#[test]
fn the_derived_times_are_computed_rather_than_truncated_to_a_divisible_lease() {
    // A lease that is not a multiple of eight still gets
    // seven-eighths of itself rather than seven-eighths of the
    // nearest multiple below, and a lease at the top of the field
    // does not wrap on the way.
    let one_hour_and_one = LeaseSeconds::new(3601).expect("a lease");
    assert_eq!(one_hour_and_one.renewal(), 1800);
    assert_eq!(one_hour_and_one.rebinding(), 3150);

    let largest = LeaseSeconds::new(i64::from(u32::MAX)).expect("a lease");
    assert_eq!(largest.renewal(), u32::MAX / 2);
    assert_eq!(largest.rebinding(), 3_758_096_383);
}

#[test]
fn the_server_identifier_the_router_and_the_nameserver_are_all_the_arrival_interface() {
    // Measured: a client that asked for nothing received the server's
    // own address as its router and its nameserver.
    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        nothing_configured(),
    )
    .encode();
    let own = SERVER_ADDRESS.octets().to_vec();

    assert_eq!(option_value(&frame, 54), Some(own.clone()));
    assert_eq!(option_value(&frame, 3), Some(own.clone()));
    assert_eq!(option_value(&frame, 6), Some(own));
}

#[test]
fn the_mask_and_the_broadcast_address_come_from_the_prefix() {
    let cases = [
        (0_u8, [0, 0, 0, 0], [255, 255, 255, 255]),
        (16, [255, 255, 0, 0], [10, 0, 255, 255]),
        (24, [255, 255, 255, 0], [10, 0, 0, 255]),
        (25, [255, 255, 255, 128], [10, 0, 0, 127]),
        (31, [255, 255, 255, 254], [10, 0, 0, 1]),
        (32, [255, 255, 255, 255], [10, 0, 0, 1]),
    ];

    for (prefix_length, netmask, broadcast) in cases {
        let facts = ServerFacts::new(SERVER_ADDRESS, prefix_length).expect("a prefix");

        assert_eq!(
            facts.netmask(),
            Ipv4Addr::from(netmask),
            "the mask of a /{prefix_length}"
        );
        assert_eq!(
            facts.broadcast(),
            Ipv4Addr::from(broadcast),
            "the broadcast address of a /{prefix_length}"
        );

        let frame = Answer::offer(
            &discover(),
            facts,
            OFFERED_ADDRESS,
            lease(),
            nothing_configured(),
        )
        .encode();
        assert_eq!(option_value(&frame, 1), Some(netmask.to_vec()));
        assert_eq!(option_value(&frame, 28), Some(broadcast.to_vec()));
    }
}

#[test]
fn an_answer_echoes_the_transaction_and_the_client_it_answers() {
    let mut datagram = Datagram::discover();
    datagram.broadcast = true;
    datagram.relay_address = Ipv4Addr::new(10, 0, 0, 254);
    let request = parse(&datagram.bytes()).expect("a DISCOVER parses");

    let answer = Answer::offer(
        &request,
        server(),
        OFFERED_ADDRESS,
        lease(),
        nothing_configured(),
    );
    let frame = answer.encode();
    let decoded = Message::decode(&mut Decoder::new(&frame)).expect("our own bytes decode");

    assert_eq!(decoded.xid(), TRANSACTION);
    assert_eq!(decoded.chaddr(), CLIENT_MAC.as_slice());
    assert_eq!(decoded.htype(), dhcproto::v4::HType::Eth);
    assert_eq!(decoded.giaddr(), Ipv4Addr::new(10, 0, 0, 254));
    assert!(
        decoded.flags().broadcast(),
        "the flag is carried back as the client set it"
    );
    assert_eq!(answer.kind(), AnswerKind::Offer);
    assert_eq!(answer.client_address(), OFFERED_ADDRESS);
    assert_eq!(answer.hardware_address(), CLIENT_MAC.as_slice());
    assert!(answer.broadcast());
}

#[test]
fn a_cleared_broadcast_flag_is_carried_back_cleared() {
    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        nothing_configured(),
    )
    .encode();
    let decoded = Message::decode(&mut Decoder::new(&frame)).expect("our own bytes decode");

    assert!(!decoded.flags().broadcast());
}

#[test]
fn an_offer_this_crate_built_decodes_as_the_message_it_describes() {
    // The encoder here is this project's own, so a decoder written
    // elsewhere reading it back is the only cross-check available
    // short of the lab.
    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        nothing_configured(),
    )
    .encode();
    let decoded = Message::decode(&mut Decoder::new(&frame)).expect("our own bytes decode");

    assert_eq!(decoded.opcode(), dhcproto::v4::Opcode::BootReply);
    assert_eq!(decoded.hlen(), 6);
    assert_eq!(decoded.yiaddr(), OFFERED_ADDRESS);
    assert_eq!(decoded.ciaddr(), Ipv4Addr::UNSPECIFIED);
    assert_eq!(decoded.siaddr(), Ipv4Addr::UNSPECIFIED);
    assert_eq!(
        decoded.opts().msg_type(),
        Some(dhcproto::v4::MessageType::Offer)
    );
    assert_eq!(
        decoded.opts().get(OptionCode::Router),
        Some(&DhcpOption::Router(vec![SERVER_ADDRESS]))
    );
    assert_eq!(
        decoded.opts().get(OptionCode::DomainNameServer),
        Some(&DhcpOption::DomainNameServer(vec![SERVER_ADDRESS]))
    );
    assert_eq!(
        decoded.opts().get(OptionCode::AddressLeaseTime),
        Some(&DhcpOption::AddressLeaseTime(43200))
    );
}

#[test]
fn an_answer_keeps_chaddr_inside_its_field_whatever_the_length_was() {
    // The other side of the guard: a reply that wrote only `hlen`
    // octets where the field is sixteen would misalign `sname`,
    // `file`, the cookie and every option after them.
    for hlen in [1_u8, 6, 16] {
        let mut datagram = Datagram::discover();
        datagram.hlen = hlen;
        datagram.chaddr = (1..=hlen).collect();
        let request = parse(&datagram.bytes()).expect("a DISCOVER parses");

        let frame = Answer::offer(
            &request,
            server(),
            OFFERED_ADDRESS,
            lease(),
            nothing_configured(),
        )
        .encode();

        assert_eq!(
            option_codes(&frame),
            MEASURED_ORDER.to_vec(),
            "the options are still where they belong for hlen {hlen}"
        );
        let decoded = Message::decode(&mut Decoder::new(&frame)).expect("our own bytes decode");
        assert_eq!(decoded.hlen(), hlen);
        assert_eq!(decoded.chaddr().len(), usize::from(hlen));
    }
}

#[test]
fn a_prefix_longer_than_an_address_is_refused() {
    assert_eq!(
        ServerFacts::new(SERVER_ADDRESS, 33),
        Err(Error::PrefixTooLong { prefix_length: 33 })
    );
    assert_eq!(
        ServerFacts::new(SERVER_ADDRESS, 255),
        Err(Error::PrefixTooLong { prefix_length: 255 })
    );
}

#[test]
fn a_lease_time_no_option_can_carry_is_refused() {
    for seconds in [0_i64, -1, -43200, i64::from(u32::MAX) + 1, i64::MAX] {
        assert_eq!(
            LeaseSeconds::new(seconds),
            Err(Error::LeaseTimeNotRepresentable { seconds }),
            "a lease of {seconds} seconds"
        );
    }
}

#[test]
fn a_lease_too_short_to_derive_the_two_times_from_is_refused() {
    // A different refusal from the one above, because the option
    // carries one second perfectly well: what cannot be carried is the
    // answer. Half of one second and seven eighths of it are both
    // zero, so the client would be told to start renewing at once and
    // given no interval to do it in.
    assert_eq!(
        LeaseSeconds::new(1),
        Err(Error::LeaseTimeTooShort {
            seconds: 1,
            shortest: 2
        })
    );

    // Two is the shortest that works, and it works because both
    // derived times come out non-zero -- which is what makes two the
    // bound rather than a number somebody liked.
    let shortest = LeaseSeconds::new(2).expect("two seconds is a lease a client can act on");
    assert_eq!(shortest.seconds(), 2);
    assert!(shortest.renewal() > 0, "half of the shortest lease");
    assert!(
        shortest.rebinding() > 0,
        "seven eighths of the shortest lease"
    );
}

#[test]
fn a_message_type_is_the_one_the_client_sent() {
    let kinds = [
        (DISCOVER, RequestKind::Discover),
        (REQUEST, RequestKind::Request),
        (4, RequestKind::Decline),
        (7, RequestKind::Release),
        (INFORM, RequestKind::Inform),
    ];

    for (code, kind) in kinds {
        let mut datagram = Datagram::discover();
        datagram.options = options(&[option(53, &[code])]);

        let request = parse(&datagram.bytes()).expect("a client message parses");

        assert_eq!(request.kind, kind, "message type {code}");
    }
}

/// `yiaddr` out of an encoded reply.
fn yiaddr(frame: &[u8]) -> Ipv4Addr {
    Message::decode(&mut Decoder::new(frame))
        .expect("our own bytes decode")
        .yiaddr()
}

#[test]
fn an_acknowledgement_echoes_a_clients_name_tenth_and_an_offer_echoes_none() {
    // Where the reference implementation was measured putting it: in
    // the acknowledgement, after the nine
    // (`dhcp-ack-echoes-the-clients-host-name`). The whole option is
    // asserted rather than its value alone, because the length octet
    // is the one length in this encoder that is not a literal.
    let name = ClientName::new("lbr1-lbrlab-1795723089").expect("a label of 22 octets");
    let frame = Answer::acknowledge(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        nothing_configured(),
        Some(name.clone()),
    )
    .encode();

    let mut expected = MEASURED_ORDER.to_vec();
    expected.push(12);
    assert_eq!(option_codes(&frame), expected);
    assert_eq!(
        option_value(&frame, 12),
        Some(b"lbr1-lbrlab-1795723089".to_vec())
    );

    // The length octet the option carries is the name's own length,
    // and the option sits before the terminator rather than in the
    // padding after it.
    let at = frame
        .windows(2)
        .position(|pair| pair == [12, 22])
        .expect("the option's code and length");
    assert!(at < terminator(&frame));

    // An offer carries none, however the client asked, which is the
    // other half of the measured row.
    let offer = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        nothing_configured(),
    )
    .encode();
    assert_eq!(option_codes(&offer), MEASURED_ORDER.to_vec());
    assert_eq!(option_value(&offer, 12), None);

    // And an acknowledgement with no name is the nine, which is what
    // a client that asked for nothing -- or asked and did not get it
    // -- receives.
    let plain = Answer::acknowledge(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        nothing_configured(),
        None,
    )
    .encode();
    assert_eq!(option_codes(&plain), MEASURED_ORDER.to_vec());
    assert_eq!(option_value(&plain, 12), None);
}

#[test]
fn a_name_the_options_length_octet_could_not_describe_is_not_echoed() {
    // The width of the field, which is this layer's to refuse: the
    // grammar that produces a name is the store's and holds it to one
    // label, and this is the bound a length octet can carry. Nothing
    // rather than an error, because a name that will not fit costs the
    // client the option and not the answer.
    assert_eq!(ClientName::new(""), None);
    assert!(ClientName::new(&"a".repeat(63)).is_some());
    assert_eq!(ClientName::new(&"a".repeat(64)), None);
    assert_eq!(ClientName::new(&"a".repeat(300)), None);
}

/// The octets of DHCP message a client must be prepared to receive.
///
/// RFC 2131 section 2 states it as an options field of at least 312
/// octets, and says the requirement implies a message of up to 576 --
/// the smallest IP datagram an IP host must accept -- so the message
/// itself is that less the twenty octets of IPv4 header and the eight
/// of UDP. A client may say it can take more, in option 57, which
/// nothing in this project reads.
const CLIENT_MUST_ACCEPT_BYTES: usize = 576 - 20 - 8;

/// The resolver a household's own configuration names, which is
/// neither the router nor the DHCP server.
const HOUSEHOLD_RESOLVER: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 8);

/// Its router, likewise.
const HOUSEHOLD_ROUTER: Ipv4Addr = Ipv4Addr::new(192, 168, 1, 3);

/// The option values a household's own `dhcpd.conf` sets, encoded as
/// an answer carries them.
///
/// The real configuration rather than an invented one: the router and
/// the resolver are two different hosts and the DHCP server is
/// neither, the three server lists all name the resolver, the search
/// list is the two suffixes that network uses, and the one route is
/// the default route.
fn household_options() -> Vec<ConfiguredOption> {
    vec![
        ConfiguredOption::addresses(3, &[HOUSEHOLD_ROUTER]).expect("one address"),
        ConfiguredOption::addresses(6, &[HOUSEHOLD_RESOLVER]).expect("one address"),
        ConfiguredOption::addresses(4, &[HOUSEHOLD_RESOLVER]).expect("one address"),
        ConfiguredOption::addresses(42, &[HOUSEHOLD_RESOLVER]).expect("one address"),
        ConfiguredOption::addresses(44, &[HOUSEHOLD_RESOLVER]).expect("one address"),
        ConfiguredOption::names(119, &["home.stillhq.com", "stillhq.com"]).expect("two names"),
        ConfiguredOption::routes(
            121,
            &[Route::new(0, Ipv4Addr::UNSPECIFIED, HOUSEHOLD_ROUTER).expect("a default route")],
        )
        .expect("one route"),
    ]
}

#[test]
fn a_list_of_addresses_is_four_octets_each_in_the_order_it_was_configured() {
    // RFC 2132 sections 3.5, 3.6, 3.8, 8.3 and 8.5: four octets per
    // address and a length that is a multiple of four. The order is
    // the configured one and is never sorted -- each of those
    // sections calls its list an order of preference, so sorting it
    // would be this layer reordering an operator's first choice.
    let first = Ipv4Addr::new(10, 0, 0, 253);
    let second = Ipv4Addr::new(10, 0, 0, 252);
    let option = ConfiguredOption::addresses(42, &[first, second]).expect("two addresses");
    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        configuring(vec![option]),
    )
    .encode();

    assert_eq!(
        option_value(&frame, 42),
        Some(vec![10, 0, 0, 253, 10, 0, 0, 252])
    );
    assert_eq!(
        option_value(&frame, 42).map(|value| value.len() % 4),
        Some(0)
    );
}

#[test]
fn the_three_server_list_codes_carry_the_same_shape_of_value() {
    // 4, 42 and 44 differ in what the addresses are for and in nothing
    // this layer can see, which is why one encoder serves all three.
    // Asserted together so that a fourth code arriving as a copy of
    // the third has somewhere to fail.
    let resolver = Ipv4Addr::new(10, 0, 0, 253);
    let options = [4, 42, 44]
        .into_iter()
        .map(|code| ConfiguredOption::addresses(code, &[resolver]).expect("one address"))
        .collect();
    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        configuring(options),
    )
    .encode();

    for code in [4, 42, 44] {
        assert_eq!(
            option_value(&frame, code),
            Some(vec![10, 0, 0, 253]),
            "option {code}"
        );
    }
}

#[test]
fn a_domain_search_list_shares_the_suffix_its_names_have_in_common() {
    // The bytes the reference implementation was measured emitting
    // for a household's two search domains, exactly
    // (`dhcp-domain-search-is-compressed`): the first name written out
    // and then a two-octet pointer at the offset where its second
    // label began, which is five octets into the option's own value.
    // Twenty octets where writing both out costs thirty-one.
    let option =
        ConfiguredOption::names(119, &["home.stillhq.com", "stillhq.com"]).expect("two names");

    assert_eq!(option.value_len(), 20);

    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        configuring(vec![option]),
    )
    .encode();

    assert_eq!(
        option_value(&frame, 119),
        Some(vec![
            0x04, b'h', b'o', b'm', b'e', 0x07, b's', b't', b'i', b'l', b'l', b'h', b'q', 0x03,
            b'c', b'o', b'm', 0x00, 0xc0, 0x05,
        ])
    );
}

#[test]
fn a_search_lists_pointers_are_offsets_into_the_options_own_value() {
    // Three measured shapes, which between them pin where the offset
    // is counted from. Two names sharing their last two labels put the
    // pointer at three, which is inside the option and nowhere near
    // any offset in the message; three names sharing suffixes produce
    // two pointers at two different depths; and two names sharing
    // nothing are both written out with no pointer at all, the root
    // never being pointed at.
    let shared = ConfiguredOption::names(119, &["aa.bb.cc", "bb.cc"]).expect("two names");
    assert_eq!(
        shared.value_len(),
        12,
        "two names sharing two labels, as measured"
    );

    let nested = ConfiguredOption::names(
        119,
        &["a.home.stillhq.com", "home.stillhq.com", "stillhq.com"],
    )
    .expect("three names");
    assert_eq!(nested.value_len(), 24, "three names sharing, as measured");

    let unrelated =
        ConfiguredOption::names(119, &["one.example", "two.invalid"]).expect("two names");
    assert_eq!(
        unrelated.value_len(),
        26,
        "two names sharing nothing, both written out"
    );

    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        configuring(vec![shared]),
    )
    .encode();

    assert_eq!(
        option_value(&frame, 119),
        Some(vec![
            0x02, b'a', b'a', 0x02, b'b', b'b', 0x02, b'c', b'c', 0x00, 0xc0, 0x03,
        ])
    );
}

#[test]
fn a_default_route_is_five_octets_of_classless_static_route() {
    // RFC 3442 section 2's destination descriptor, in the case a
    // reader of that section gets wrong and the case a household's own
    // configuration is: a prefix length of zero makes no octet of the
    // destination significant, so the route is one length octet and
    // four of router and nothing else.
    let route = Route::new(0, Ipv4Addr::UNSPECIFIED, HOUSEHOLD_ROUTER).expect("a default route");
    let option = ConfiguredOption::routes(121, &[route]).expect("one route");

    assert_eq!(option.value_len(), 5);

    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        configuring(vec![option]),
    )
    .encode();

    assert_eq!(option_value(&frame, 121), Some(vec![0x00, 192, 168, 1, 3]));
}

#[test]
fn a_classless_route_carries_only_the_significant_octets_of_its_destination() {
    // The three prefix lengths measured together, concatenated with no
    // separator and no count: a /0 contributing no destination octets,
    // a /24 contributing three and a /32 contributing four, for
    // twenty-two octets in all.
    let routes = [
        Route::new(0, Ipv4Addr::UNSPECIFIED, HOUSEHOLD_ROUTER).expect("a default route"),
        Route::new(24, Ipv4Addr::new(10, 0, 1, 0), Ipv4Addr::new(10, 0, 0, 254)).expect("a /24"),
        Route::new(32, Ipv4Addr::new(10, 0, 2, 5), Ipv4Addr::new(10, 0, 0, 253))
            .expect("a host route"),
    ];
    let option = ConfiguredOption::routes(121, &routes).expect("three routes");

    assert_eq!(option.value_len(), 22);

    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        configuring(vec![option]),
    )
    .encode();

    assert_eq!(
        option_value(&frame, 121),
        Some(vec![
            0x00, 192, 168, 1, 3, 24, 10, 0, 1, 10, 0, 0, 254, 32, 10, 0, 2, 5, 10, 0, 0, 253,
        ])
    );
}

#[test]
fn a_route_this_layer_could_not_write_truthfully_is_refused() {
    // Both refusals are statements about the field rather than about
    // the operator: only the significant octets travel, so a
    // destination carrying bits below its prefix would reach a client
    // as a different route, and a prefix longer than an address has
    // bits describes no destination at all. The store refuses both
    // from an operator who types one.
    assert_eq!(
        Route::new(33, Ipv4Addr::UNSPECIFIED, HOUSEHOLD_ROUTER),
        Err(Error::PrefixTooLong { prefix_length: 33 })
    );
    assert_eq!(
        Route::new(8, Ipv4Addr::new(10, 0, 0, 1), HOUSEHOLD_ROUTER),
        Err(Error::DestinationBelowItsPrefix {
            destination: Ipv4Addr::new(10, 0, 0, 1),
            prefix_length: 8,
        })
    );

    // A /25 sends four octets of destination, so the bits between the
    // prefix and the octet boundary are travelling and have to be
    // zero like any other.
    assert!(Route::new(25, Ipv4Addr::new(10, 0, 1, 128), HOUSEHOLD_ROUTER).is_ok());
    assert!(Route::new(25, Ipv4Addr::new(10, 0, 1, 129), HOUSEHOLD_ROUTER).is_err());
}

#[test]
fn a_configured_router_and_nameserver_replace_the_derived_ones_in_their_measured_places() {
    // The value changes and the position does not. Option 3 is eighth
    // and option 6 ninth whether the value is the interface's address
    // or an operator's, because the position is measured
    // (`dhcp-unasked-option-set`) and the value is a row.
    let options = vec![
        ConfiguredOption::addresses(3, &[HOUSEHOLD_ROUTER]).expect("one address"),
        ConfiguredOption::addresses(6, &[HOUSEHOLD_RESOLVER]).expect("one address"),
    ];
    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        NetworkFacts::new(None, options),
    )
    .encode();

    assert_eq!(option_codes(&frame), MEASURED_ORDER.to_vec());
    assert_eq!(option_value(&frame, 3), Some(vec![192, 168, 1, 3]));
    assert_eq!(option_value(&frame, 6), Some(vec![192, 168, 1, 8]));
    assert_eq!(
        option_value(&frame, 54),
        Some(SERVER_ADDRESS.octets().to_vec()),
        "the server identifier is the interface's address and is not configurable"
    );
}

#[test]
fn a_configured_router_can_name_several_routers_in_order_of_preference() {
    // One address is the minimum RFC 2132 section 3.5 states and not
    // the maximum, and the order is the operator's.
    let option = ConfiguredOption::addresses(3, &[HOUSEHOLD_ROUTER, Ipv4Addr::new(192, 168, 1, 4)])
        .expect("two addresses");
    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        NetworkFacts::new(None, vec![option]),
    )
    .encode();

    assert_eq!(
        option_value(&frame, 3),
        Some(vec![192, 168, 1, 3, 192, 168, 1, 4])
    );
}

#[test]
fn the_configured_codes_with_no_measured_place_follow_the_domain_name_in_code_order() {
    // A household's whole option set, and the order teneral chose for
    // it: the measured nine, then option 15 tenth, then the five codes
    // with no measured place of their own, lowest first. The reference
    // implementation emits the same fifteen options in a different
    // order -- the reverse of its own command line, with option 15
    // eighth (`dhcp-configured-option-order`) -- which is why this
    // order is documented as a choice and why the differential rig
    // records the difference instead of comparing it.
    let frame = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        configuring(household_options()),
    )
    .encode();

    let mut expected = MEASURED_ORDER.to_vec();
    expected.extend_from_slice(&[15, 4, 42, 44, 119, 121]);
    assert_eq!(option_codes(&frame), expected);

    // And in the order the rows came back in rather than the order
    // they were handed over: the same set, shuffled, is the same
    // answer.
    let mut shuffled = household_options();
    shuffled.reverse();
    let again = Answer::offer(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        configuring(shuffled),
    )
    .encode();
    assert_eq!(again, frame);
}

#[test]
fn a_refusal_carries_no_configured_option_however_the_network_is_configured() {
    // A refusal describes no configuration at all, so it carries
    // neither the domain nor an option value -- the same ruling the
    // mask and the router already get, and for the same reason: a NAK
    // that described a network would be describing one the client is
    // being told it is not on.
    let frame = Answer::refuse(&discover(), server()).encode();

    assert_eq!(option_codes(&frame), vec![53, 54]);
    for code in [3, 4, 6, 15, 42, 44, 119, 121] {
        assert_eq!(option_value(&frame, code), None, "option {code}");
    }
}

#[test]
fn an_answer_to_an_inform_carries_the_configured_options_too() {
    // An INFORM asks for exactly the configuration an answer derives,
    // and a configured router is the clearest case of it: a client
    // that asked where to send its traffic should not be told the
    // DHCP server's own address when an operator wrote down the
    // router's.
    let frame = Answer::inform(&inform(), server(), configuring(household_options())).encode();

    assert_eq!(option_value(&frame, 3), Some(vec![192, 168, 1, 3]));
    assert_eq!(option_value(&frame, 6), Some(vec![192, 168, 1, 8]));
    assert_eq!(option_value(&frame, 51), None, "an INFORM gets no lease");
    assert_eq!(
        option_codes(&frame),
        vec![53, 54, 1, 28, 3, 6, 15, 4, 42, 44, 119, 121]
    );
}

#[test]
fn an_option_value_an_options_length_octet_could_not_describe_is_not_carried() {
    // The width of the field, which is this layer's to state: the
    // store refuses a configured value above it, measured without the
    // compression above, so this is the bound being honest rather
    // than a case an operator can produce. Nothing rather than an
    // error, as for a client's name and a zone's suffix.
    let many: Vec<Ipv4Addr> = (1..=64).map(|last| Ipv4Addr::new(10, 1, 0, last)).collect();

    assert_eq!(
        ConfiguredOption::addresses(4, &many[..63]).map(|option| option.value_len()),
        Some(252),
        "sixty-three addresses is 252 octets and fits"
    );
    assert_eq!(
        ConfiguredOption::addresses(4, &many).map(|option| option.value_len()),
        None,
        "sixty-four is 256 and does not"
    );
    assert_eq!(ConfiguredOption::addresses(4, &[]), None);
    assert_eq!(ConfiguredOption::routes(121, &[]), None);
    assert_eq!(ConfiguredOption::names::<&str>(119, &[]), None);
}

#[test]
fn a_name_with_a_label_the_wire_cannot_carry_is_not_an_option_value() {
    // A label's length octet spends its top two bits saying it is not
    // a compression pointer, so sixty-three is the longest label there
    // is; an empty label is not a label at all. The store refuses
    // both, and here the option is dropped rather than the answer.
    assert!(ConfiguredOption::names(119, &[format!("{}.example", "a".repeat(63))]).is_some());
    assert_eq!(
        ConfiguredOption::names(119, &[format!("{}.example", "a".repeat(64))]),
        None
    );
    assert_eq!(ConfiguredOption::names(119, &["a..example"]), None);
    assert_eq!(ConfiguredOption::names(119, &[""]), None);
}

#[test]
fn the_capacity_an_answer_reserves_is_the_length_it_encodes_to() {
    // Two statements of one option set -- the sum and the sequence of
    // pushes -- so this is what catches an option written and not
    // counted. Across every shape of answer there is, because the
    // option set differs in each: a refusal has two options, an answer
    // to an INFORM six, an offer nine, and the configured ones are
    // guarded by the same test the mask is.
    let name = ClientName::new("kettle").expect("a label");
    let answers = [
        Answer::refuse(&discover(), server()),
        Answer::inform(&inform(), server(), nothing_configured()),
        Answer::inform(&inform(), server(), configuring(household_options())),
        Answer::offer(
            &discover(),
            server(),
            OFFERED_ADDRESS,
            lease(),
            nothing_configured(),
        ),
        Answer::offer(
            &discover(),
            server(),
            OFFERED_ADDRESS,
            lease(),
            configuring(household_options()),
        ),
        Answer::acknowledge(
            &discover(),
            server(),
            OFFERED_ADDRESS,
            lease(),
            configuring(household_options()),
            Some(name),
        ),
        worst_case(),
    ];

    for answer in answers {
        let reserved = answer.datagram_bytes();
        let frame = answer.encode();

        assert_eq!(
            frame.len(),
            reserved,
            "the reservation and the bytes disagree for {:?}",
            answer.kind()
        );
    }
}

#[test]
fn a_households_whole_option_set_fits_what_a_client_must_be_prepared_to_accept() {
    // The claim that matters for a deployment, asserted against RFC
    // 2131 section 2's number rather than against the padding floor:
    // the real configuration, the longest client name there is and a
    // suffix, in one answer, with room to spare.
    let name = ClientName::new(&"a".repeat(63)).expect("the longest label there is");
    let answer = Answer::acknowledge(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        configuring(household_options()),
        Some(name),
    );

    assert_eq!(answer.encode().len(), 412);
    assert!(answer.datagram_bytes() < CLIENT_MUST_ACCEPT_BYTES);
}

#[test]
fn an_answer_carrying_every_option_at_its_largest_exceeds_what_a_client_must_accept() {
    // Not a property to be proud of, and asserted so that it cannot
    // change without somebody noticing. Nothing here or in the store
    // bounds the options of one answer as a sum: each value is refused
    // above 255 octets, and seven of them at that bound with a suffix
    // and a client's name beside them is a datagram no client is
    // obliged to receive and that no link will carry unfragmented.
    //
    // No configuration this front-end exists to serve comes near it --
    // the test above is the real one -- and what it would take to
    // bound is recorded where the decision belongs rather than here.
    let answer = worst_case();

    assert_eq!(answer.encode().len(), 2386);
    assert!(answer.datagram_bytes() > CLIENT_MUST_ACCEPT_BYTES);
}

/// An answer carrying every option this layer can write, each at the
/// largest value the store would have accepted for it.
///
/// Built rather than asserted about a constant: the question "does the
/// largest answer fit" is a question about the bytes, and a number
/// somebody wrote down beside the encoder is a number the encoder can
/// drift away from.
fn worst_case() -> Answer {
    let addresses: Vec<Ipv4Addr> = (1..=63).map(|last| Ipv4Addr::new(10, 1, 0, last)).collect();
    // Four names sharing nothing, so that compression saves none of
    // it: three labels of the longest there is and a fourth sized to
    // bring the value to exactly the bound.
    let longest = "a".repeat(63);
    let names = vec![
        longest.clone(),
        "b".repeat(63),
        "c".repeat(63),
        "d".repeat(58),
    ];
    let search = ConfiguredOption::names(119, &names).expect("four names");
    assert_eq!(search.value_len(), 255, "the bound, exactly");

    let routes =
        vec![Route::new(0, Ipv4Addr::UNSPECIFIED, HOUSEHOLD_ROUTER).expect("a default route"); 51];
    let table = ConfiguredOption::routes(121, &routes).expect("fifty-one routes");
    assert_eq!(table.value_len(), 255, "the bound, exactly");

    let mut options = vec![search, table];
    for code in [3, 4, 6, 42, 44] {
        options.push(ConfiguredOption::addresses(code, &addresses).expect("sixty-three addresses"));
    }

    let suffix = DomainName::new(&[longest.as_str(); 4].join("."))
        .expect("a suffix the length octet can just describe");
    let name = ClientName::new(&longest).expect("the longest label there is");

    Answer::acknowledge(
        &discover(),
        server(),
        OFFERED_ADDRESS,
        lease(),
        NetworkFacts::new(Some(suffix), options),
        Some(name),
    )
}
