//! teneral's DHCPv4 front-end as a subject of the rig, and what a
//! DHCPv4 case may assert on.
//!
//! One captured request, against the configuration the case records,
//! through the real parser, the real decision layer and the real
//! store. Nothing here is a stand-in for any of those: the whole value
//! of a differential case is that teneral's own bytes go beside
//! dnsmasq's, so a fake anywhere in this path would make the case an
//! assertion about the fake.
//!
//! What is *not* here is the socket. A reply leaves by one of three
//! paths -- broadcast, unicast by ordinary routing, or a hand-built
//! frame below the IP layer -- and two of them need a privilege this
//! test target does not have. So the rig asks the send path for its
//! choice of delivery, which is a value, and compares that against
//! where the captured reply went. What is left untested here is "the
//! bytes left the right file descriptor", which is what the lab
//! measures with a real client instead.
//!
//! The field names are in this file rather than in `compare.rs`
//! because they are this protocol's: a `yiaddr`, an option code and a
//! hardware address mean nothing to the DNS front-end, and the generic
//! half of the rig is the shape of a comparison rather than its
//! vocabulary.

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex, PoisonError};

use teneral_dhcp::datapath::{self, UNNAMESPACED};
use teneral_dhcp::decide::{Arrival, Decider, Egress, Reply as Answer};
use teneral_dhcp::wire::{self, ServerFacts};
use teneral_store::BindingStore;

use crate::compare::hex;
use crate::configure;
use crate::corpus::Configuration;
use crate::frame::{self, Frame};
use crate::subject::{Answered, Reply};

/// Every header field a case may assert on, for the message a
/// mistyped one gets.
const HEADER_FIELDS: &[&str] = &[
    "op", "htype", "hlen", "hops", "xid", "secs", "flags", "ciaddr", "yiaddr", "siaddr", "giaddr",
    "chaddr", "sname", "file",
];

/// The names that are not header fields.
const OTHER_FIELDS: &[&str] = &[
    "option-codes",
    "option-<code>",
    "ethernet-destination",
    "ip-source",
    "ip-destination",
    "payload-length",
];

/// The agreements a case may assert.
const AGREEMENTS: &[&str] = &[
    "yiaddr-matches-ip-destination",
    "chaddr-matches-ethernet-destination",
];

/// One reply, as the layer below the decision would have been given
/// it.
#[derive(Debug)]
pub struct Sent {
    /// The bytes of the reply itself.
    pub datagram: Vec<u8>,
    /// The address the reply is sent from, which is the address of the
    /// interface the answer was derived from.
    ///
    /// Read off the reply rather than off the case, because a frame
    /// built below the IP layer carries it and the answer's own server
    /// identifier carries it too: a case comparing it is checking that
    /// the two cannot disagree.
    pub source: Ipv4Addr,
    /// Where they were to go.
    pub delivery: Delivery,
}

/// How a reply was to be addressed.
///
/// A shape of the rig's own rather than the datapath's, so that this
/// file says what a case compares; it is built from the datapath's own
/// choice of delivery, which is the function RFC 2131 section 4.1
/// specifies and the one part of the send path that is a judgement
/// rather than a system call.
#[derive(Debug, PartialEq, Eq)]
pub enum Delivery {
    /// To every client on the link.
    Broadcast,
    /// By ordinary routing, to an address the client holds.
    Unicast {
        /// The address it holds.
        address: Ipv4Addr,
    },
    /// Below the IP layer, to a client that holds no address.
    BelowIp {
        /// The address the IP packet is addressed to.
        address: Ipv4Addr,
        /// The hardware address the frame is addressed to.
        hardware_address: Vec<u8>,
    },
}

impl Delivery {
    /// The address the IP packet carrying this reply is addressed to.
    pub fn ip_destination(&self) -> Ipv4Addr {
        match self {
            Delivery::Broadcast => Ipv4Addr::BROADCAST,
            Delivery::Unicast { address } | Delivery::BelowIp { address, .. } => *address,
        }
    }

    /// The hardware address the frame is addressed to, where this
    /// layer decides it.
    ///
    /// `None` for a unicast by ordinary routing: the kernel resolves
    /// that one from the address, so teneral does not choose it and a
    /// case must not compare it.
    pub fn ethernet_destination(&self) -> Option<Vec<u8>> {
        match self {
            Delivery::Broadcast => Some(vec![0xff; 6]),
            Delivery::Unicast { .. } => None,
            Delivery::BelowIp {
                hardware_address, ..
            } => Some(hardware_address.clone()),
        }
    }
}

/// An egress that keeps what it was given instead of sending it, with
/// the delivery the real send path would have chosen.
#[derive(Debug, Default)]
struct Recorder {
    sent: Mutex<Vec<Sent>>,
}

impl Recorder {
    /// Everything recorded, oldest first.
    fn taken(&self) -> Result<Vec<Sent>, String> {
        let mut held = self.sent.lock().unwrap_or_else(PoisonError::into_inner);

        Ok(std::mem::take(&mut held))
    }
}

impl Egress for Recorder {
    fn send(&self, reply: &Answer<'_>) -> std::io::Result<()> {
        let delivery = match datapath::delivery(reply)? {
            datapath::Delivery::Broadcast => Delivery::Broadcast,
            datapath::Delivery::Unicast { address } => Delivery::Unicast { address },
            datapath::Delivery::BelowIp {
                address,
                hardware_address,
            } => Delivery::BelowIp {
                address,
                hardware_address: hardware_address.to_vec(),
            },
        };

        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Sent {
                datagram: reply.datagram().to_vec(),
                source: reply.server_address(),
                delivery,
            });

        Ok(())
    }
}

/// What teneral answers the captured request with.
pub fn answer(configuration: &Configuration, request_frame: &[u8]) -> Result<Answered, String> {
    let request = frame::read(request_frame)
        .map_err(|why| format!("the captured request {why}"))?
        .datagram;

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|why| format!("cannot build a runtime for the subject: {why}"))?;

    runtime.block_on(decide(configuration, &request))
}

/// Build the store the case describes, and ask the front-end.
async fn decide(configuration: &Configuration, datagram: &[u8]) -> Result<Answered, String> {
    let directory = configure::Directory::new(&configuration.name)?;
    let store = configure::store(&directory, configuration).await?;

    let decider = Decider::new(
        Arc::clone(&store) as Arc<dyn BindingStore>,
        Recorder::default(),
    );
    let server = ServerFacts::new(configuration.server_address, configuration.prefix_length)
        .map_err(|why| format!("the case's server address and prefix are not usable: {why}"))?;
    let arrival = Arrival {
        namespace: UNNAMESPACED,
        ifname: &configuration.interface,
        server,
    };

    // The parse is part of the subject rather than ahead of it. A
    // refusal here is one of teneral's answers -- the front-end
    // declines four kinds of request the reference implementation
    // considers -- so it has to reach the comparison as a silence with
    // its reason, not as a failure of the rig.
    let parsed = match wire::parse(datagram) {
        Ok(parsed) => parsed,
        Err(why) => return Ok(Answered::Silent(format!("the datagram was refused: {why}"))),
    };

    let decided = decider
        .answer(&arrival, &parsed)
        .await
        .map_err(|why| format!("the front-end could not answer the captured request: {why}"))?;

    let mut sent = decider.egress().taken()?;
    if sent.len() > 1 {
        return Err(format!(
            "the front-end sent {} replies to one request, and a case compares one",
            sent.len()
        ));
    }
    match sent.pop() {
        Some(one) => Ok(Answered::Sent(Box::new(one) as Box<dyn Reply>)),
        None => Ok(Answered::Silent(format!("{:?}", decided.outcome))),
    }
}

impl Reply for Sent {
    fn difference(&self, name: &str, captured: &[u8]) -> Result<Option<String>, String> {
        let theirs = frame::read(captured).map_err(|why| format!("the captured reply {why}"))?;
        let ours = ours(self).map_err(|why| format!("teneral's reply {why}"))?;

        if let Some(code) = name.strip_prefix("option-")
            && code != "codes"
        {
            let code: u8 = code.parse().map_err(|_| {
                format!("`{name}` names no field: after `option-` comes an option code, 0 to 255")
            })?;
            return Ok(option(code, &theirs, &ours));
        }

        let found = match name {
            "op" => octets(theirs.op, ours.op),
            "htype" => octets(theirs.htype, ours.htype),
            "hlen" => octets(theirs.hlen, ours.hlen),
            "hops" => octets(theirs.hops, ours.hops),
            "xid" => bytes(&theirs.xid, &ours.xid),
            "secs" => numbers(theirs.secs, ours.secs),
            "flags" => bytes(&theirs.flags, &ours.flags),
            "ciaddr" => addresses(theirs.ciaddr, ours.ciaddr),
            "yiaddr" => addresses(theirs.yiaddr, ours.yiaddr),
            "siaddr" => addresses(theirs.siaddr, ours.siaddr),
            "giaddr" => addresses(theirs.giaddr, ours.giaddr),
            "chaddr" => bytes(&theirs.chaddr, &ours.chaddr),
            "sname" => bytes(&theirs.sname, &ours.sname),
            "file" => bytes(&theirs.file, &ours.file),
            "option-codes" => codes(&theirs, &ours),
            "ethernet-destination" => match self.delivery.ethernet_destination() {
                Some(chosen) => bytes(&theirs.ethernet_destination, &chosen),
                None => {
                    return Err(format!(
                        "`{name}` cannot be asserted on this reply: teneral is sending it by \
                         ordinary routing, so the kernel resolves the hardware address and \
                         teneral never chooses one. Assert `ip-destination` instead."
                    ));
                }
            },
            "ip-source" => addresses(theirs.ip_source, self.source),
            "ip-destination" => addresses(theirs.ip_destination, self.delivery.ip_destination()),
            "payload-length" => lengths(theirs.datagram.len(), ours.datagram.len()),
            unknown => {
                return Err(format!(
                    "`{unknown}` names no field of a dhcpv4 case. One asserts on one of {}, one \
                     of {}, or `option-<code>` for the value of one option.",
                    HEADER_FIELDS.join(", "),
                    OTHER_FIELDS.join(", "),
                ));
            }
        };

        Ok(found)
    }

    fn agreement(&self, name: &str) -> Result<(), String> {
        let ours = ours(self).map_err(|why| format!("teneral's reply {why}"))?;

        agreement(name, &ours, Some(self))
    }

    fn agreement_in_capture(&self, name: &str, captured: &[u8]) -> Result<(), String> {
        let theirs = frame::read(captured).map_err(|why| format!("the captured reply {why}"))?;

        agreement(name, &theirs, None)
    }

    fn rendering(&self) -> String {
        format!(
            "{} octets of BOOTP message, addressed {:?}",
            self.datagram.len(),
            self.delivery
        )
    }
}

/// teneral's reply read the same way the captured one is.
///
/// The datagram is teneral's own bytes; the addressing comes from the
/// delivery the send path chose, because the headers around the
/// datagram are written by the kernel on two of the three paths and so
/// are not teneral's to compare.
fn ours(sent: &Sent) -> Result<Frame, String> {
    // A datagram rather than a frame, so it is read by wrapping it in
    // the one shape this reader understands: the fields it compares
    // all live in the BOOTP message, and the addressing is read off
    // the delivery instead.
    frame::read(&synthetic(sent))
}

/// teneral's datagram inside the smallest frame that carries it.
///
/// Built here and nowhere near the front-end, and never compared as
/// bytes: only the BOOTP fields inside it are read, and the addressing
/// a case asserts on comes from the delivery. The addresses and ports
/// below are the protocol's own constants, so that the reader above
/// accepts the frame at all.
fn synthetic(sent: &Sent) -> Vec<u8> {
    let destination = sent.delivery.ip_destination();
    let hardware = sent
        .delivery
        .ethernet_destination()
        .unwrap_or_else(|| vec![0; 6]);

    let mut frame = Vec::new();
    frame.extend_from_slice(&hardware);
    frame.extend_from_slice(&[0; 6]);
    frame.extend_from_slice(&[0x08, 0x00]);
    frame.extend_from_slice(&[0x45, 0x00, 0, 0, 0, 0, 0, 0, 64, 17, 0, 0]);
    frame.extend_from_slice(&sent.source.octets());
    frame.extend_from_slice(&destination.octets());
    frame.extend_from_slice(&67_u16.to_be_bytes());
    frame.extend_from_slice(&68_u16.to_be_bytes());
    frame.extend_from_slice(&[0, 0, 0, 0]);
    frame.extend_from_slice(&sent.datagram);
    frame
}

/// An agreement within one reply.
fn agreement(name: &str, reply: &Frame, sent: Option<&Sent>) -> Result<(), String> {
    match name {
        "yiaddr-matches-ip-destination" => {
            let destination = match sent {
                Some(sent) => sent.delivery.ip_destination(),
                None => reply.ip_destination,
            };
            if reply.yiaddr != destination {
                return Err(format!(
                    "the reply offers {} and was addressed to {destination}, and the case \
                     asserts that the two agree -- which is how a case can hold a reply whose \
                     address teneral chose differently",
                    reply.yiaddr
                ));
            }
            Ok(())
        }
        "chaddr-matches-ethernet-destination" => {
            let destination = match sent {
                Some(sent) => match sent.delivery.ethernet_destination() {
                    Some(chosen) => chosen,
                    None => {
                        return Err(
                            "teneral is sending this reply by ordinary routing, so it chooses no \
                             hardware address and this agreement cannot hold of it"
                                .to_owned(),
                        );
                    }
                },
                None => reply.ethernet_destination.clone(),
            };
            let hardware = reply
                .chaddr
                .get(..usize::from(reply.hlen))
                .ok_or_else(|| "the reply's hlen is longer than chaddr".to_owned())?;
            if hardware != destination.as_slice() {
                return Err(format!(
                    "the reply names the hardware address {} and the frame went to {}, and the \
                     case asserts that the two agree",
                    hex(hardware),
                    hex(&destination)
                ));
            }
            Ok(())
        }
        unknown => Err(format!(
            "`{unknown}` names no agreement of a dhcpv4 case. One asserts one of {}.",
            AGREEMENTS.join(", ")
        )),
    }
}

fn octets(theirs: u8, ours: u8) -> Option<String> {
    (theirs != ours).then(|| format!("the capture has {theirs} and teneral produced {ours}"))
}

fn numbers(theirs: u16, ours: u16) -> Option<String> {
    (theirs != ours).then(|| format!("the capture has {theirs} and teneral produced {ours}"))
}

fn lengths(theirs: usize, ours: usize) -> Option<String> {
    (theirs != ours).then(|| {
        format!("the capture has {theirs} octets of BOOTP message and teneral produced {ours}")
    })
}

fn addresses(theirs: Ipv4Addr, ours: Ipv4Addr) -> Option<String> {
    (theirs != ours).then(|| format!("the capture has {theirs} and teneral produced {ours}"))
}

fn bytes(theirs: &[u8], ours: &[u8]) -> Option<String> {
    (theirs != ours).then(|| {
        format!(
            "the capture has {} and teneral produced {}",
            hex(theirs),
            hex(ours)
        )
    })
}

fn codes(theirs: &Frame, ours: &Frame) -> Option<String> {
    let mine = ours.option_codes();
    let yours = theirs.option_codes();

    (mine != yours).then(|| {
        format!("the capture carries {yours:?} in that order and teneral produced {mine:?}",)
    })
}

/// One option's value, which both replies must carry.
fn option(code: u8, theirs: &Frame, ours: &Frame) -> Option<String> {
    match (theirs.option(code), ours.option(code)) {
        (Some(yours), Some(mine)) if yours == mine => None,
        (Some(yours), Some(mine)) => Some(format!(
            "the capture carries {} and teneral produced {}",
            hex(yours),
            hex(mine)
        )),
        (Some(yours), None) => Some(format!(
            "the capture carries {} and teneral's reply does not carry option {code} at all",
            hex(yours)
        )),
        (None, Some(mine)) => Some(format!(
            "teneral carries {} and the captured reply does not carry option {code} at all",
            hex(mine)
        )),
        (None, None) => Some(format!("neither reply carries option {code}")),
    }
}
