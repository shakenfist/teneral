//! The comparison: teneral's reply beside the captured one, field by
//! field.
//!
//! Field-wise and not byte-wise, and that is a correction rather than
//! a concession. Several things in a reply cannot be compared byte for
//! byte without asserting something false. Which address comes out of
//! a pool is teneral's own choice and dnsmasq's is by client identity.
//! The IP and UDP checksums are recomputed by whoever puts the frame
//! on the wire -- for two of teneral's three DHCP delivery paths that
//! is the kernel -- so they are not teneral's bytes to compare, and
//! the identification and differentiated-services fields of the IPv4
//! header are in the same position. And whether a name in an answer is
//! written out or compressed is each implementation's own choice,
//! which RFC 1035 section 4.1.4 leaves optional and a receiver has to
//! accept either way round.
//!
//! So a case names the fields it asserts, and this reports **every**
//! difference rather than the first. One byte offset tells a reader
//! that two replies differ; a list of fields tells them what teneral
//! got wrong, which is usually more than one thing and never usefully
//! described by whichever happens to come first.
//!
//! # What is generic here, and what is not
//!
//! Everything in this file is the *shape* of a comparison and knows no
//! protocol: the three lists a case names, that a silence is an answer
//! and is compared as one, and the message each kind of difference
//! gets. Which fields exist, and how two replies differ in one of
//! them, is the protocol's -- behind [`crate::subject::Reply`],
//! implemented in `dhcpv4.rs` and in `dns.rs`. A second protocol is
//! what proved that split was real rather than asserted: adding DNS
//! moved the BOOTP field names out of this file and changed nothing
//! else in it.

use crate::corpus::{Comparison, Expect};
use crate::subject::Answered;

/// Compare one case's captured reply with teneral's answer.
///
/// Returns every problem it found. An empty list is a pass.
pub fn compare(
    comparison: &Comparison,
    response: Option<&[u8]>,
    answered: &Answered,
) -> Vec<String> {
    let mut problems = Vec::new();

    if comparison.expect == Expect::Silence {
        return silence(answered, response);
    }

    let Some(response) = response else {
        return vec![
            "the case records no reply and expects teneral to send one, which cannot be \
             compared against anything. A case whose capture holds no reply has \
             `expect = \"silence\"`."
                .to_owned(),
        ];
    };

    let reply = match answered {
        Answered::Sent(reply) => reply,
        Answered::Silent(why) => {
            return vec![format!(
                "the capture holds a reply and teneral sent nothing: {why}. Either teneral has \
                 stopped answering a request it used to answer, or this is a divergence, in \
                 which case the case says `expect = \"silence\"` and says why in `asserts`."
            )];
        }
    };

    for name in &comparison.fields {
        match reply.difference(name, response) {
            Err(why) => problems.push(why),
            Ok(Some(difference)) => problems.push(format!(
                "{name} differs and the case asserts that it matches: {difference}"
            )),
            Ok(None) => {}
        }
    }

    for name in &comparison.diverges {
        match reply.difference(name, response) {
            Err(why) => problems.push(why),
            Ok(None) => problems.push(format!(
                "{name} now agrees with the capture, and the case records it as a deliberate \
                 divergence. Either teneral has changed or the reference has; move {name} from \
                 `diverges` to `fields` and say so in `asserts`."
            )),
            Ok(Some(_)) => {}
        }
    }

    for name in &comparison.agree {
        if let Err(why) = reply.agreement_in_capture(name, response) {
            problems.push(format!("the capture: {why}"));
        }
        if let Err(why) = reply.agreement(name) {
            problems.push(format!("teneral: {why}"));
        }
    }

    problems
}

/// A case whose whole assertion is that teneral says nothing.
fn silence(answered: &Answered, response: Option<&[u8]>) -> Vec<String> {
    match answered {
        Answered::Silent(_) => Vec::new(),
        Answered::Sent(reply) => {
            let also = match response {
                Some(_) => {
                    "the reference implementation answered it too, and the case records \
                            teneral's silence as the difference"
                }
                None => "nothing answered it in the capture",
            };
            vec![format!(
                "the case asserts that teneral sends nothing and it answered {}. {also}, so \
                 this is teneral's behaviour changing rather than the case being wrong.",
                reply.rendering()
            )]
        }
    }
}

/// Octets as a reader of a failure should see them.
///
/// Here rather than in either protocol's module because both quote
/// bytes in a failure, and a reader should not have to notice that the
/// two chose different separators.
pub fn hex(octets: &[u8]) -> String {
    octets
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<Vec<String>>()
        .join(":")
}
