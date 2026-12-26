//! teneral's DNS front-end as a subject of the rig, and what a DNS
//! case may assert on.
//!
//! One captured query, against the configuration the case records,
//! answered by a real `hickory-server` holding a real catalog built
//! from a real store. Nothing here stands in for any of those, for the
//! reason the DHCPv4 subject beside it has none either: a case is
//! worth having because teneral's own bytes go beside dnsmasq's, so a
//! fake anywhere in this path would make the case an assertion about
//! the fake.
//!
//! # Why this one does bind a socket
//!
//! The DHCPv4 subject stops short of the socket, because two of its
//! three delivery paths need a privilege this target does not have and
//! because *where* a DHCP reply was addressed is half of what the
//! corpus has to defend. Neither applies here. A DNS exchange is
//! ordinary unicast UDP between two addresses that both exist, so
//! there is nothing about the addressing to assert and nothing below
//! the IP layer to build; and the thing being compared is what comes
//! out of hickory's own encoder, which is reachable only by asking it.
//! So the catalog is served on an ephemeral loopback port, the
//! captured query is sent to it as the client sent it, and the reply
//! is the datagram that comes back.
//!
//! An ephemeral port rather than 53, so that cases running at the same
//! time cannot collide. The rule about not binding a listening socket
//! in a test process is about processes that *also* spawn children,
//! because a child holds a copy of every descriptor until it execs;
//! this target spawns none.
//!
//! # A fixture is a DNS message and not a frame
//!
//! A DHCPv4 fixture is a whole Ethernet frame because the measurements
//! it has to defend include where a reply was addressed. A DNS fixture
//! is the DNS message carried inside the frames of the same capture,
//! because an exchange between two addresses that both exist has
//! nothing below the IP layer worth carrying -- and the thing compared
//! is the message, field by field.
//!
//! # The length difference that is not a defect
//!
//! hickory writes an answer's owner name out in full where dnsmasq
//! writes a two-octet pointer to the question's copy of it, so one A
//! record for `printer.n1.lab` costs fourteen octets more here. RFC
//! 1035 section 4.1.4 makes compression optional and a receiver must
//! accept either form, so `message-length` is a divergence a case
//! declares rather than a bug to chase, and `answer-records` compares
//! the names themselves -- which is the assertion worth making.

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use teneral_dns::hickory_server::Server;
use teneral_dns::{Prefix, UpstreamSockets, catalog_for};
use teneral_store::BindingStore;

use crate::configure;
use crate::corpus::Configuration;
use crate::message::{self, AA, Message, QR, RA, RD, Section, TC};
use crate::subject::{Answered, Reply};

/// Every field a case may assert on, for the message a mistyped one
/// gets.
const FIELDS: &[&str] = &[
    "id",
    "flags",
    "opcode",
    "rcode",
    "qr",
    "aa",
    "tc",
    "rd",
    "ra",
    "question",
    "question-count",
    "answer-count",
    "authority-count",
    "additional-count",
    "answer-records",
    "authority-records",
    "additional-records",
    "answer-ttls",
    "authority-ttls",
    "additional-ttls",
    "message-length",
];

/// The agreements a case may assert.
const AGREEMENTS: &[&str] = &["counts-match-sections", "answer-names-the-question"];

/// How long a reply may take before the case fails instead of hanging.
const PATIENCE: Duration = Duration::from_secs(5);

/// Upstream sockets made where the rig is running.
///
/// A case runs in one namespace -- the container's -- so there is no
/// second one for a query to leave by, and a handle on a namespace
/// would be a handle on the one the rig is already in. What the
/// daemon hands the front-end instead is a handle on the namespace the
/// query arrived in; which namespace a socket ends up in is a kernel
/// fact no case here can observe, and the lab is where it is measured.
struct RigSockets;

impl UpstreamSockets for RigSockets {
    fn datagram(&self, local: SocketAddr) -> std::io::Result<tokio::net::UdpSocket> {
        let socket = std::net::UdpSocket::bind(local)?;
        socket.set_nonblocking(true)?;

        tokio::net::UdpSocket::from_std(socket)
    }

    fn stream(
        &self,
        server: SocketAddr,
        bind: Option<SocketAddr>,
    ) -> std::io::Result<tokio::net::TcpSocket> {
        let socket = match server {
            SocketAddr::V4(_) => tokio::net::TcpSocket::new_v4()?,
            SocketAddr::V6(_) => tokio::net::TcpSocket::new_v6()?,
        };

        if let Some(bind) = bind {
            socket.bind(bind)?;
        }

        Ok(socket)
    }
}

/// teneral's answer to a captured query.
struct Answer {
    /// The reply as it came off the socket.
    bytes: Vec<u8>,
    /// And read apart, which is what the fields are read from.
    message: Message,
}

/// What teneral answers the captured query with.
pub fn answer(configuration: &Configuration, query: &[u8]) -> Result<Answered, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|why| format!("cannot build a runtime for the subject: {why}"))?;

    runtime.block_on(ask(configuration, query))
}

/// Build the store and the catalog the case describes, serve them, and
/// ask the captured query.
async fn ask(configuration: &Configuration, query: &[u8]) -> Result<Answered, String> {
    let directory = configure::Directory::new(&configuration.name)?;
    let store = configure::store(&directory, configuration).await?;
    let bindings = Arc::clone(&store) as Arc<dyn BindingStore>;

    // The prefix comes from the interface the query arrived on rather
    // than from the network, because that is what it is: it decides
    // which reverse names this socket is authoritative for, and one
    // network may be served on more than one interface.
    let prefix = Prefix::new(configuration.server_address, configuration.prefix_length)
        .map_err(|why| format!("the case's server address and prefix are not usable: {why}"))?;
    let catalog = catalog_for(
        &bindings,
        &configuration.name,
        configuration.server_address,
        prefix,
        &(Arc::new(RigSockets) as Arc<dyn UpstreamSockets>),
    )
    .await
    .map_err(|why| {
        format!(
            "cannot build a catalog for the network {}: {why}",
            configuration.name
        )
    })?;

    let socket = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|why| format!("cannot bind a loopback port to serve the case on: {why}"))?;
    let served: SocketAddr = socket
        .local_addr()
        .map_err(|why| format!("cannot read back the port the case was served on: {why}"))?;
    let mut server = Server::new(catalog);
    server.register_socket(socket);

    let client = tokio::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(|why| format!("cannot bind a loopback port to ask the query from: {why}"))?;
    client
        .send_to(query, served)
        .await
        .map_err(|why| format!("cannot send the captured query: {why}"))?;

    let mut buffer = vec![0_u8; 4096];
    let read = match tokio::time::timeout(PATIENCE, client.recv(&mut buffer)).await {
        Ok(Ok(read)) => read,
        Ok(Err(why)) => return Err(format!("cannot read teneral's reply: {why}")),
        // A query a front-end answers nothing at all to is a silence,
        // which is an answer and is compared as one. Every refusal
        // this front-end makes is a reply with a response code, so
        // reaching this is itself a finding.
        Err(_) => {
            return Ok(Answered::Silent(format!(
                "nothing came back within {PATIENCE:?}"
            )));
        }
    };
    buffer.truncate(read);

    let message = message::read(&buffer).map_err(|why| format!("teneral's reply {why}"))?;

    Ok(Answered::Sent(Box::new(Answer {
        bytes: buffer,
        message,
    }) as Box<dyn Reply>))
}

impl Reply for Answer {
    fn difference(&self, name: &str, captured: &[u8]) -> Result<Option<String>, String> {
        let theirs = message::read(captured).map_err(|why| format!("the captured reply {why}"))?;
        let ours = &self.message;

        let found = match name {
            "id" => numbers(theirs.id, ours.id),
            "flags" => flags(theirs.flags, ours.flags),
            "opcode" => numbers(theirs.opcode(), ours.opcode()),
            "rcode" => numbers(theirs.rcode(), ours.rcode()),
            "qr" => bit(QR, "qr", &theirs, ours),
            "aa" => bit(AA, "aa", &theirs, ours),
            "tc" => bit(TC, "tc", &theirs, ours),
            "rd" => bit(RD, "rd", &theirs, ours),
            "ra" => bit(RA, "ra", &theirs, ours),
            "question" => strings(&theirs.question, &ours.question),
            "question-count" => numbers(theirs.counts[0], ours.counts[0]),
            "answer-count" => numbers(theirs.counts[1], ours.counts[1]),
            "authority-count" => numbers(theirs.counts[2], ours.counts[2]),
            "additional-count" => numbers(theirs.counts[3], ours.counts[3]),
            "answer-records" => records(Section::Answer, &theirs, ours),
            "authority-records" => records(Section::Authority, &theirs, ours),
            "additional-records" => records(Section::Additional, &theirs, ours),
            "answer-ttls" => ttls(Section::Answer, &theirs, ours),
            "authority-ttls" => ttls(Section::Authority, &theirs, ours),
            "additional-ttls" => ttls(Section::Additional, &theirs, ours),
            "message-length" => lengths(theirs.octets, ours.octets),
            unknown => {
                return Err(format!(
                    "`{unknown}` names no field of a dns case. One asserts on one of {}.",
                    FIELDS.join(", ")
                ));
            }
        };

        Ok(found)
    }

    fn agreement(&self, name: &str) -> Result<(), String> {
        agreement(name, &self.message)
    }

    fn agreement_in_capture(&self, name: &str, captured: &[u8]) -> Result<(), String> {
        let theirs = message::read(captured).map_err(|why| format!("the captured reply {why}"))?;

        agreement(name, &theirs)
    }

    fn rendering(&self) -> String {
        // The bytes are what the case's `response_bytes` counts and
        // the message is what it asserts on; the length is restated
        // here so that a reader of a failure does not have to trust
        // that the two agree.
        format!(
            "{} octets on the wire: {}",
            self.bytes.len(),
            self.message.rendering()
        )
    }
}

/// An agreement within one reply.
///
/// Both of these are statements a reply makes about itself rather than
/// comparisons with the capture, which is what lets a case assert them
/// where the two implementations legitimately answer differently.
fn agreement(name: &str, reply: &Message) -> Result<(), String> {
    match name {
        "counts-match-sections" => {
            for (which, label) in [
                (Section::Answer, "answer"),
                (Section::Authority, "authority"),
                (Section::Additional, "additional"),
            ] {
                let stated = usize::from(which.count(reply));
                let present = reply.section(which).len();
                if stated != present {
                    return Err(format!(
                        "the header says the {label} section holds {stated} record(s) and \
                         {present} were read out of the message, so the counts and the sections \
                         disagree"
                    ));
                }
            }
            Ok(())
        }
        "answer-names-the-question" => {
            let asked = reply
                .question
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_owned();
            for record in reply.section(Section::Answer) {
                if !record.name.eq_ignore_ascii_case(&asked) {
                    return Err(format!(
                        "the question asks about {asked} and an answer record is owned by {}, \
                         and the case asserts that every answer names the question -- which is \
                         how a case holds a reply whose owner name the two implementations \
                         encoded differently",
                        record.name
                    ));
                }
            }
            Ok(())
        }
        unknown => Err(format!(
            "`{unknown}` names no agreement of a dns case. One asserts one of {}.",
            AGREEMENTS.join(", ")
        )),
    }
}

fn numbers<N: PartialEq + std::fmt::Display>(theirs: N, ours: N) -> Option<String> {
    (theirs != ours).then(|| format!("the capture has {theirs} and teneral produced {ours}"))
}

fn strings(theirs: &str, ours: &str) -> Option<String> {
    (theirs != ours).then(|| format!("the capture has `{theirs}` and teneral produced `{ours}`"))
}

fn lengths(theirs: usize, ours: usize) -> Option<String> {
    (theirs != ours).then(|| {
        format!("the capture has {theirs} octets of DNS message and teneral produced {ours}")
    })
}

fn flags(theirs: u16, ours: u16) -> Option<String> {
    (theirs != ours).then(|| {
        format!(
            "the capture has {theirs:#06x} and teneral produced {ours:#06x}, differing in \
             {:#06x}",
            theirs ^ ours
        )
    })
}

/// One flag bit, named.
fn bit(mask: u16, name: &str, theirs: &Message, ours: &Message) -> Option<String> {
    let set = |flags: u16| if flags & mask == mask { "set" } else { "clear" };

    (theirs.flags & mask != ours.flags & mask).then(|| {
        format!(
            "the capture has {name} {} and teneral produced it {}",
            set(theirs.flags),
            set(ours.flags)
        )
    })
}

/// One section's records, without their lifetimes.
fn records(which: Section, theirs: &Message, ours: &Message) -> Option<String> {
    let yours = theirs.records(which);
    let mine = ours.records(which);

    (yours != mine).then(|| {
        format!("the capture carries {yours:?} in that order and teneral produced {mine:?}")
    })
}

/// One section's lifetimes, in record order.
fn ttls(which: Section, theirs: &Message, ours: &Message) -> Option<String> {
    let yours = theirs.ttls(which);
    let mine = ours.ttls(which);

    (yours != mine).then(|| format!("the capture carries {yours:?} and teneral produced {mine:?}"))
}
