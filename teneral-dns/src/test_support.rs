//! What this crate's tests are built from.
//!
//! A real store in a directory of its own, a real `hickory-server`
//! with a real UDP socket on loopback, and queries written as wire
//! bytes by hand. Nothing is faked, and that is not thrift: what these
//! tests check is that one network's names stay out of another's and
//! that the bytes of a denial are the right bytes, and a fake of either
//! the store or the server would be a second implementation of exactly
//! the thing under test.
//!
//! # Two networks publishing the same name, every time
//!
//! [`Lab`] builds the arrangement this phase exists for: two networks,
//! each publishing the zone `lan`, each holding the name `printer.lan`
//! -- at *different addresses*. The only thing that tells them apart is
//! which socket a query arrived on. This is a stronger fixture than two
//! networks holding one address, because a name that resolves to
//! somebody else's host is a working connection to the wrong machine,
//! where a wrong address simply does not work. A test that passed
//! against one network would prove nothing here, so the fixture does
//! not offer one.
//!
//! # Why the query is hand-written
//!
//! The query bytes are assembled from a header, a name and two
//! sixteen-bit fields in [`query_bytes`], and the reply's header is
//! read back out of the datagram in [`Header`] rather than decoded. A
//! test that built its query with the server's own encoder and read
//! its reply with the server's own decoder could pass while both ends
//! agreed on the wrong thing; these two functions are the only place
//! in the crate that knows what a DNS header looks like, and they
//! disagree with the server by construction.
//!
//! # Why binding a socket here is allowed
//!
//! The rule is that no test binds a listening socket in a test process
//! that *also starts child processes*, because `Command::spawn` forks
//! and execs within one call and a child holds a copy of every open
//! descriptor until it execs -- so a listener bound and dropped goes on
//! answering inside that child. This crate's tests start no process at
//! all, so the hazard does not exist here. The daemon's own tests,
//! which do spawn children, are where the rule bites.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::time::Duration;

use hickory_server::Server;
use hickory_server::proto::op::Message;
use hickory_server::proto::rr::rdata::SOA;
use hickory_server::proto::rr::{RData, Record, RecordType};
use hickory_server::proto::serialize::binary::BinDecodable;
use hickory_server::zone_handler::Catalog;
use teneral_store::{
    Actor, BindingStore, ClientIdentity, Clock, RecordData, Selector, SelectorKind, SqliteStore,
};
use tokio::net::UdpSocket;

use crate::catalog_for;

/// Distinguishes the directories of tests running at the same time in
/// the same process.
static NEXT: AtomicU32 = AtomicU32::new(0);

/// The first network.
pub(crate) const ALPHA: &str = "alpha";
/// The second network.
pub(crate) const BETA: &str = "beta";

/// The zone suffix *both* networks publish. The same suffix in two
/// networks is two unrelated zones, which is the property every test
/// here leans on.
pub(crate) const SUFFIX: &str = "lan";

/// The label both networks hold, at different addresses.
pub(crate) const LABEL: &str = "printer";

/// The owner name that label makes in either network.
pub(crate) const NAME: &str = "printer.lan";

/// How long either zone says its records may be cached for.
///
/// Six hundred seconds, which is what a declared authoritative zone on
/// the reference implementation was observed emitting, so the measured
/// case is the one the fixture reproduces.
pub(crate) const ZONE_TTL: u32 = 600;

/// What `printer.lan` answers with in alpha.
pub(crate) const ALPHA_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 11);

/// What the same name answers with in beta. A different address in the
/// same prefix: the two networks are indistinguishable except by which
/// socket the query arrived on.
pub(crate) const BETA_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 12);

/// The lease time either network gives out.
pub(crate) const LEASE_SECONDS: i64 = 43200;

/// Who the fixture's writes are attributed to.
pub(crate) fn operator() -> Actor {
    Actor::Peer(1000)
}

/// A directory holding one test's store, removed when the test ends.
struct Directory {
    /// Where it is.
    path: PathBuf,
}

impl Directory {
    /// A directory named after `label`, so that a leftover one says
    /// which test left it.
    fn new(label: &str) -> Self {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "teneral-dns-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));

        std::fs::create_dir_all(&path).expect("a temporary directory for a test");

        Self { path }
    }
}

impl Drop for Directory {
    fn drop(&mut self) {
        // The directory rather than the file: the write-ahead log
        // leaves a `-wal` and a `-shm` beside the database. A failure
        // to clean up is not the test's verdict and is not reported.
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

/// A clock a test moves by hand, because a lease expires at an instant.
#[derive(Debug)]
pub(crate) struct TestClock {
    /// Now, in seconds since the Unix epoch.
    now: AtomicI64,
}

impl TestClock {
    /// A clock stopped at a round instant well inside the range a
    /// lease time can be added to.
    fn new() -> Self {
        Self {
            now: AtomicI64::new(1_700_000_000),
        }
    }

    /// Move time on by `seconds`.
    ///
    /// A test that slept instead would be one somebody later makes
    /// faster, and what they would shorten is the margin it was
    /// measuring.
    pub(crate) fn advance(&self, seconds: i64) {
        self.now.fetch_add(seconds, Ordering::Relaxed);
    }
}

impl Clock for TestClock {
    fn unix_seconds(&self) -> i64 {
        self.now.load(Ordering::Relaxed)
    }
}

/// Two networks publishing the same zone and the same name.
pub(crate) struct Lab {
    /// Kept so that the directory outlives the store inside it.
    _directory: Directory,
    /// The store both networks' handlers read.
    pub(crate) store: Arc<SqliteStore>,
    /// The clock the store reads.
    pub(crate) clock: Arc<TestClock>,
}

impl Lab {
    /// Two networks, each publishing `lan`, with nothing in either
    /// zone yet.
    pub(crate) async fn new(label: &str) -> Self {
        let directory = Directory::new(label);
        let clock = Arc::new(TestClock::new());
        let store = Arc::new(
            SqliteStore::with_clock(directory.path.join("store.sqlite"), Arc::clone(&clock) as _)
                .await
                .expect("a store in the test's own directory"),
        );

        for network in [ALPHA, BETA] {
            store
                .create_network(&operator(), network)
                .await
                .expect("a network");
            store
                .create_zone(&operator(), network, SUFFIX, i64::from(ZONE_TTL))
                .await
                .expect("the same suffix in both networks");
        }

        Lab {
            _directory: directory,
            store,
            clock,
        }
    }

    /// The store as the front-end holds it.
    pub(crate) fn store(&self) -> Arc<dyn BindingStore> {
        Arc::clone(&self.store) as Arc<dyn BindingStore>
    }

    /// Publish another zone in `network`, beside the one every test
    /// starts with.
    pub(crate) async fn zone(&self, network: &str, suffix: &str) {
        self.store
            .create_zone(&operator(), network, suffix, i64::from(ZONE_TTL))
            .await
            .expect("another zone");
    }

    /// Write a record an operator configured.
    pub(crate) async fn record(&self, network: &str, name: &str, address: Ipv4Addr) {
        self.store
            .create_static_record(&operator(), network, name, &RecordData::A(address))
            .await
            .expect("a static record");
    }

    /// Give a client in `network` a reservation carrying a host name.
    pub(crate) async fn binding(
        &self,
        network: &str,
        mac: &str,
        address: Ipv4Addr,
        hostname: &str,
    ) {
        let selector = Selector::new(SelectorKind::Mac, mac).expect("a hardware address");

        self.store
            .create_binding(&operator(), network, &selector, address, Some(hostname))
            .await
            .expect("a binding");
    }

    /// Have `network` accept the name a client asks to be called.
    ///
    /// Off is every network's default, so a test about a client's own
    /// name turns it on deliberately -- which is what an operator does,
    /// and is why the fixture does not hide it.
    pub(crate) async fn accept_client_names(&self, network: &str) {
        let view = self.store.read().await.expect("a view");
        let found = view
            .network(network)
            .await
            .expect("the network")
            .expect("a network the fixture created");
        drop(view);

        self.store
            .update_network(
                &operator(),
                network,
                &found.cursor,
                found.lease_seconds,
                true,
            )
            .await
            .expect("the client-name switch");
    }

    /// Record a client in `network` holding `address` on a lease and
    /// asking to be called `hostname`.
    pub(crate) async fn lease(&self, network: &str, mac: &str, address: Ipv4Addr, hostname: &str) {
        let identity = ClientIdentity::new()
            .with(SelectorKind::Mac, mac)
            .expect("a hardware address");

        self.store
            .acquire_lease(
                &operator(),
                network,
                &identity,
                address,
                LEASE_SECONDS,
                Some(hostname),
            )
            .await
            .expect("a named lease");
    }

    /// Both networks served at once, each on a socket of its own.
    ///
    /// One catalog and one server per network, which is the arrangement
    /// the daemon will have per served interface: the socket is what
    /// picks the catalog, so two sockets answering from two catalogs is
    /// the whole of the isolation mechanism under test.
    pub(crate) async fn serve(&self) -> Served {
        Served {
            alpha: Listener::new(catalog_for(&self.store(), ALPHA).await.expect("a catalog")).await,
            beta: Listener::new(catalog_for(&self.store(), BETA).await.expect("a catalog")).await,
        }
    }
}

/// One network's catalog, behind a bound UDP socket on loopback.
pub(crate) struct Listener {
    /// Kept alive for as long as the test wants answers: dropping it
    /// aborts the tasks serving the socket.
    _server: Server<Catalog>,
    /// Where to send a query.
    address: SocketAddr,
}

impl Listener {
    /// Bind an ephemeral loopback port and serve `catalog` on it.
    async fn new(catalog: Catalog) -> Self {
        let (server, address) = bind_serving(catalog).await;

        Self {
            _server: server,
            address,
        }
    }

    /// Ask for `name` and `rtype`, and return the reply's header read
    /// from the bytes beside the reply decoded.
    pub(crate) async fn reply(&self, name: &str, rtype: RecordType) -> Reply {
        reply_from(self.address, name, rtype).await
    }
}

/// Bind an ephemeral loopback port and serve `catalog` on it.
///
/// An ephemeral port rather than 53. The build container *can* bind a
/// privileged port -- it has a network namespace of its own where
/// unprivileged ports start at zero -- but two tests running at once
/// cannot both have 53, and a suite that cannot run in parallel is a
/// suite somebody stops running.
pub(crate) async fn bind_serving(catalog: Catalog) -> (Server<Catalog>, SocketAddr) {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("an ephemeral loopback port");
    let address = socket.local_addr().expect("the port it got");

    let mut server = Server::new(catalog);
    server.register_socket(socket);

    (server, address)
}

/// Send one query to `address` and read the reply.
pub(crate) async fn reply_from(address: SocketAddr, name: &str, rtype: RecordType) -> Reply {
    // A fixed identifier, asserted on the way back: a reply carrying
    // another one is a reply to somebody else's query, which on a
    // shared loopback is worth ruling out rather than assuming.
    let id = 0x4e2a;
    let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .expect("a client socket");
    client
        .send_to(&query_bytes(id, name, rtype), address)
        .await
        .expect("a query sent to the server");

    let mut buffer = vec![0_u8; 4096];
    let read = tokio::time::timeout(Duration::from_secs(5), client.recv(&mut buffer))
        .await
        .expect("a reply within five seconds")
        .expect("a reply");
    buffer.truncate(read);

    let header = Header::of(&buffer);
    assert_eq!(
        header.id, id,
        "the reply carries the query's own identifier"
    );

    Reply {
        header,
        message: Message::from_bytes(&buffer).expect("a reply this crate's server emitted"),
        bytes: buffer,
    }
}

/// Both networks, served at once.
pub(crate) struct Served {
    /// Alpha's socket.
    pub(crate) alpha: Listener,
    /// Beta's socket.
    pub(crate) beta: Listener,
}

/// A reply, as bytes and as records.
pub(crate) struct Reply {
    /// The header, read out of the datagram by hand.
    pub(crate) header: Header,
    /// The reply decoded, for the record contents.
    pub(crate) message: Message,
    /// The datagram itself.
    pub(crate) bytes: Vec<u8>,
}

impl Reply {
    /// The addresses in the answer section, lowest first.
    pub(crate) fn addresses(&self) -> Vec<Ipv4Addr> {
        let mut found: Vec<Ipv4Addr> = self
            .message
            .answers
            .iter()
            .filter_map(|record| match &record.data {
                RData::A(address) => Some(**address),
                _ => None,
            })
            .collect();
        found.sort_unstable();
        found
    }

    /// The one SOA in the authority section.
    pub(crate) fn authority_soa(&self) -> &SOA {
        let records: Vec<&Record> = self.message.authorities.iter().collect();
        assert_eq!(
            records.len(),
            1,
            "a denial from an authoritative zone carries exactly its SOA"
        );

        match &records[0].data {
            RData::SOA(soa) => soa,
            other => panic!("the authority section holds {other:?} rather than an SOA"),
        }
    }

    /// The time to live the authority section's SOA carries.
    pub(crate) fn authority_ttl(&self) -> u32 {
        self.message.authorities[0].ttl
    }

    /// The time to live every record in the answer section carries,
    /// which a test asserts is one value.
    pub(crate) fn answer_ttls(&self) -> Vec<u32> {
        self.message
            .answers
            .iter()
            .map(|record| record.ttl)
            .collect()
    }
}

/// A DNS message header, read out of a datagram rather than decoded.
///
/// Twelve octets: an identifier, a sixteen-bit flags word and four
/// counts. Written here by hand so that a test's expectation about the
/// `aa` bit or the authority count is an expectation about the bytes on
/// the wire and not about what the server's own decoder made of them.
#[derive(Debug)]
pub(crate) struct Header {
    /// The query's identifier, copied into the reply.
    pub(crate) id: u16,
    /// The flags word, whole, so a test can assert the exact value the
    /// reference implementation was measured emitting.
    pub(crate) flags: u16,
    /// How many questions the reply restates.
    pub(crate) questions: u16,
    /// How many records are in the answer section.
    pub(crate) answers: u16,
    /// How many are in the authority section.
    pub(crate) authorities: u16,
    /// How many are in the additional section.
    pub(crate) additionals: u16,
}

/// The `qr` bit: this message is a response.
pub(crate) const QR: u16 = 0x8000;
/// The `aa` bit: the responder is authoritative for the question.
pub(crate) const AA: u16 = 0x0400;
/// The `rd` bit, echoed from the query: recursion was desired.
pub(crate) const RD: u16 = 0x0100;
/// The `ra` bit: recursion is available.
pub(crate) const RA: u16 = 0x0080;

/// NOERROR, which with an empty answer section is NODATA.
pub(crate) const NOERROR: u16 = 0;
/// NXDOMAIN: the name does not exist.
pub(crate) const NXDOMAIN: u16 = 3;
/// REFUSED: the server will not answer this question.
pub(crate) const REFUSED: u16 = 5;

impl Header {
    /// The header of `datagram`.
    fn of(datagram: &[u8]) -> Self {
        assert!(
            datagram.len() >= 12,
            "a DNS message is at least a twelve octet header, got {}",
            datagram.len()
        );

        Self {
            id: be16(datagram, 0),
            flags: be16(datagram, 2),
            questions: be16(datagram, 4),
            answers: be16(datagram, 6),
            authorities: be16(datagram, 8),
            additionals: be16(datagram, 10),
        }
    }

    /// The four-bit response code at the bottom of the flags word.
    pub(crate) fn rcode(&self) -> u16 {
        self.flags & 0x000f
    }

    /// Whether the `aa` bit is set.
    pub(crate) fn authoritative(&self) -> bool {
        self.flags & AA == AA
    }

    /// The four counts, so a test can assert the shape of a reply in
    /// one comparison the way a packet capture reads it.
    pub(crate) fn counts(&self) -> (u16, u16, u16, u16) {
        (
            self.questions,
            self.answers,
            self.authorities,
            self.additionals,
        )
    }
}

/// A sixteen-bit big-endian field at `at`.
fn be16(bytes: &[u8], at: usize) -> u16 {
    u16::from(bytes[at]) << 8 | u16::from(bytes[at + 1])
}

/// A query for `name` and `rtype`, as the octets a client sends.
///
/// No EDNS and no additional records, so a reply's additional count is
/// the server's own doing rather than an echo of ours.
fn query_bytes(id: u16, name: &str, rtype: RecordType) -> Vec<u8> {
    let mut query = Vec::with_capacity(32);

    query.extend_from_slice(&id.to_be_bytes());
    // The flags word of a recursive query: everything clear but `rd`.
    query.extend_from_slice(&RD.to_be_bytes());
    // One question, and nothing in the other three sections.
    query.extend_from_slice(&1_u16.to_be_bytes());
    query.extend_from_slice(&0_u16.to_be_bytes());
    query.extend_from_slice(&0_u16.to_be_bytes());
    query.extend_from_slice(&0_u16.to_be_bytes());

    for label in name.trim_end_matches('.').split('.') {
        let length =
            u8::try_from(label.len()).expect("a test asking about a label of 63 octets or fewer");
        query.push(length);
        query.extend_from_slice(label.as_bytes());
    }
    // The root label, which ends the name.
    query.push(0);

    query.extend_from_slice(&u16::from(rtype).to_be_bytes());
    // Class IN.
    query.extend_from_slice(&1_u16.to_be_bytes());

    query
}
