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
//!
//! # The stub upstream, and why it is on port 53
//!
//! `make test` runs with no network at all, so a test about forwarding
//! cannot reach a resolver and has to bring one: [`StubUpstream`] is a
//! few lines of UDP that answers one name and counts what it was asked.
//! It binds **port 53**, not an ephemeral port, because the store keys
//! an upstream resolver `(network, address)` with no port column -- a
//! resolver is always reached on 53. Two stubs therefore differ by
//! address rather than by port, which the whole of `127.0.0.0/8` being
//! local makes free: [`stub_address`] hands out a fresh loopback address
//! per stub, so tests running at the same time in the same process do
//! not collide.
//!
//! Counting what the stub was asked is how "nothing left the box" is
//! asserted. A test of a hygiene rule does not check only that the
//! answer is a denial -- a forwarder that asked upstream and then
//! denied the name anyway would pass that -- it checks that the stub
//! was asked nothing, which is the property the rule exists for.

use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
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
use crate::prefix::Prefix;
use crate::runtime::UpstreamSockets;

/// Distinguishes the directories of tests running at the same time in
/// the same process.
static NEXT: AtomicU32 = AtomicU32::new(0);

/// Upstream sockets made where the test is running.
///
/// These tests have one namespace, which is whichever one the build
/// container is in, so "the namespace the query arrived in" and "the
/// namespace this thread is in" are the same thing here and a handle
/// on a namespace would be a handle on that one. What a namespace
/// actually changes is a kernel fact no test running under
/// `--network none` can observe, and the lab is where it is proved;
/// this exists so that a test can ask for the stub upstream it bound
/// itself.
pub(crate) struct LocalSockets;

impl UpstreamSockets for LocalSockets {
    fn datagram(&self, local: SocketAddr) -> std::io::Result<UdpSocket> {
        let socket = std::net::UdpSocket::bind(local)?;
        socket.set_nonblocking(true)?;

        UdpSocket::from_std(socket)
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

/// The socket source every catalog in these tests is built with.
pub(crate) fn local_sockets() -> Arc<dyn UpstreamSockets> {
    Arc::new(LocalSockets) as Arc<dyn UpstreamSockets>
}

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

/// The address the interface either network is served on carries, and
/// so what `ns.lan` answers with in both.
///
/// The same address in both, like everything else about these two
/// networks: what tells them apart is which socket a query arrived on.
pub(crate) const SERVER_ADDRESS: Ipv4Addr = Ipv4Addr::new(10, 0, 0, 1);

/// The prefix the interface either network is served on carries.
///
/// The same prefix in both, which is the point: the two networks are
/// numbered identically and only the socket a query arrived on tells
/// them apart. `10.0.0.11` reverses to the same name in both, and the
/// answer must differ.
pub(crate) fn prefix() -> Prefix {
    Prefix::new(SERVER_ADDRESS, 24).expect("a /24 in the test's own text")
}

/// A name no zone here publishes, used for everything about forwarding.
pub(crate) const OUTSIDE: &str = "shared.example";

/// What alpha's upstream says `shared.example` is.
pub(crate) const ALPHA_UPSTREAM_ANSWER: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 1);

/// What beta's upstream says the *same* name is.
///
/// A different address for one name is the whole of the cache test: a
/// name that resolves differently in two networks is the ordinary
/// split-horizon case, and a resolver cache two networks could reach
/// would answer the second with the first's value.
pub(crate) const BETA_UPSTREAM_ANSWER: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 2);

/// How long a stub upstream says its answer may be cached.
///
/// Long enough that a shared cache would certainly still hold it when
/// the second network asks, which is what makes the test about sharing
/// rather than about timing.
pub(crate) const UPSTREAM_TTL: u32 = 3600;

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

    /// Write an alias an operator configured.
    pub(crate) async fn alias(&self, network: &str, name: &str, target: &str) {
        self.store
            .create_static_record(
                &operator(),
                network,
                name,
                &RecordData::Cname(target.to_owned()),
            )
            .await
            .expect("an alias");
    }

    /// Write a text record an operator configured.
    pub(crate) async fn text(&self, network: &str, name: &str, strings: &[&str]) {
        self.store
            .create_static_record(
                &operator(),
                network,
                name,
                &RecordData::Txt(strings.iter().map(|string| (*string).to_owned()).collect()),
            )
            .await
            .expect("a text record");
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

    /// Have `network` forward to the resolver at `address`.
    pub(crate) async fn resolver(&self, network: &str, address: Ipv4Addr) {
        self.store
            .create_upstream_resolver(&operator(), network, address)
            .await
            .expect("an upstream resolver");
    }

    /// Have `network` send `name`, and everything beneath it, to the
    /// resolver at `address` instead of answering it out of its zone.
    pub(crate) async fn forward(&self, network: &str, name: &str, address: Ipv4Addr) {
        self.store
            .create_forward_name(&operator(), network, name, address)
            .await
            .expect("a forwarded name");
    }

    /// One network's catalog, as a served interface in it would have.
    ///
    /// The one place in these tests that names the four things a
    /// catalog is built from, so that a test which only wants one
    /// says which network and nothing else -- and so that a fifth
    /// thing arriving is one edit here rather than one per test.
    pub(crate) async fn catalog(&self, network: &str) -> crate::Result<Catalog> {
        catalog_for(
            &self.store(),
            network,
            SERVER_ADDRESS,
            prefix(),
            &local_sockets(),
        )
        .await
    }

    /// Both networks served at once, each on a socket of its own.
    ///
    /// One catalog and one server per network, which is the arrangement
    /// the daemon will have per served interface: the socket is what
    /// picks the catalog, so two sockets answering from two catalogs is
    /// the whole of the isolation mechanism under test.
    pub(crate) async fn serve(&self) -> Served {
        Served {
            alpha: Listener::new(self.catalog(ALPHA).await.expect("a catalog")).await,
            beta: Listener::new(self.catalog(BETA).await.expect("a catalog")).await,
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

    /// The names in the answer section's PTR records, in order.
    pub(crate) fn ptr_names(&self) -> Vec<String> {
        self.message
            .answers
            .iter()
            .filter_map(|record| match &record.data {
                RData::PTR(name) => Some(name.to_ascii()),
                _ => None,
            })
            .collect()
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

    /// The owner names in the answer section, in order.
    ///
    /// In order and not sorted, because the order is what a chase
    /// asserts: a client following a chain reads the records in the
    /// order they arrive.
    pub(crate) fn answer_names(&self) -> Vec<String> {
        self.message
            .answers
            .iter()
            .map(|record| record.name.to_ascii())
            .collect()
    }

    /// The targets of the answer section's alias records, in order.
    pub(crate) fn cname_targets(&self) -> Vec<String> {
        self.message
            .answers
            .iter()
            .filter_map(|record| match &record.data {
                RData::CNAME(target) => Some(target.to_ascii()),
                _ => None,
            })
            .collect()
    }

    /// The character-strings of the answer section's text records,
    /// one list per record.
    ///
    /// A list of lists and not a flat list, because one record holding
    /// two strings and two records holding one each are different
    /// answers and this is the distinction the type exists to make.
    pub(crate) fn txt_strings(&self) -> Vec<Vec<String>> {
        self.message
            .answers
            .iter()
            .filter_map(|record| match &record.data {
                RData::TXT(text) => Some(
                    text.txt_data
                        .iter()
                        .map(|string| String::from_utf8_lossy(string).into_owned())
                        .collect(),
                ),
                _ => None,
            })
            .collect()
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

/// The next loopback address a stub upstream may have.
///
/// Counted from `127.0.0.2`, so the first two stubs of a run are the
/// `127.0.0.2` and `127.0.0.3` a reader expects, and every later one is
/// somewhere else in a `/8` that is entirely local. An address per stub
/// rather than a port per stub, because the store has no port column
/// and a resolver is always reached on 53.
static NEXT_STUB: AtomicU32 = AtomicU32::new(2);

/// A loopback address nothing else in this process is using.
pub(crate) fn stub_address() -> Ipv4Addr {
    let next = NEXT_STUB.fetch_add(1, Ordering::Relaxed);

    Ipv4Addr::from(Ipv4Addr::LOCALHOST.to_bits() & 0xff00_0000 | (next & 0x00ff_ffff))
}

/// An upstream resolver of a few lines, on a loopback address of its
/// own.
///
/// It answers one name with one address and everything else with
/// NXDOMAIN, and it remembers every name it was asked about. The
/// remembering is the point: a test that a query was *not* forwarded
/// asserts against this list, because a front-end that asked upstream
/// and then denied the name anyway would satisfy any assertion about
/// the answer alone.
///
/// The reply is assembled by hand, like the queries this crate's tests
/// send, and for the same reason: a stub that encoded its answer with
/// the library the subject decodes it with could agree with the subject
/// about the wrong thing.
pub(crate) struct StubUpstream {
    /// Where it listens, which is what goes in the store.
    address: Ipv4Addr,
    /// Every name it was asked about, in order.
    asked: Arc<Mutex<Vec<String>>>,
    /// The task serving the socket, aborted when this is dropped.
    task: tokio::task::JoinHandle<()>,
}

impl StubUpstream {
    /// A stub answering `name` with `address`, on a loopback address of
    /// its own.
    pub(crate) async fn answering(name: &str, address: Ipv4Addr) -> Self {
        let listen = stub_address();
        let socket = UdpSocket::bind(SocketAddr::from((listen, 53)))
            .await
            .unwrap_or_else(|error| panic!("a stub upstream on {listen}:53: {error}"));

        let asked = Arc::new(Mutex::new(Vec::new()));
        let answers = (name.trim_end_matches('.').to_lowercase(), address);
        let recorded = Arc::clone(&asked);

        let task = tokio::spawn(async move {
            let mut buffer = vec![0_u8; 4096];
            loop {
                let Ok((read, from)) = socket.recv_from(&mut buffer).await else {
                    return;
                };
                let query = &buffer[..read];
                let Some((asked_name, question)) = question_of(query) else {
                    continue;
                };

                recorded
                    .lock()
                    .expect("the stub's own list")
                    .push(asked_name.clone());

                let held = (asked_name == answers.0).then_some(answers.1);
                let reply = stub_reply(query, question, held);
                let _ = socket.send_to(&reply, from).await;
            }
        });

        Self {
            address: listen,
            asked,
            task,
        }
    }

    /// Where the store should be told to forward to.
    pub(crate) fn address(&self) -> Ipv4Addr {
        self.address
    }

    /// Every name this stub was asked about.
    pub(crate) fn asked(&self) -> Vec<String> {
        self.asked.lock().expect("the stub's own list").clone()
    }

    /// That nothing was asked of it at all.
    ///
    /// The assertion a hygiene rule is really about: the datagram that
    /// did not leave.
    pub(crate) fn asked_nothing(&self) {
        assert_eq!(
            self.asked(),
            Vec::<String>::new(),
            "something was forwarded to the stub upstream at {}",
            self.address
        );
    }
}

impl Drop for StubUpstream {
    fn drop(&mut self) {
        // The socket lives in the task, so aborting it is what closes
        // the socket. Without this a stub would go on holding its
        // address for the rest of the test binary's run.
        self.task.abort();
    }
}

/// The name a query asks about, and how many octets its question
/// section takes.
///
/// Read out of the datagram by hand rather than decoded, and `None` for
/// anything that is not one well-formed question -- a stub that panicked
/// on a malformed datagram would be a test that failed for the wrong
/// reason.
fn question_of(query: &[u8]) -> Option<(String, usize)> {
    let mut at = 12;
    let mut labels: Vec<String> = Vec::new();

    loop {
        let length = usize::from(*query.get(at)?);
        at += 1;
        if length == 0 {
            break;
        }
        // No compression in a question, so a length octet with its top
        // bits set is not something to follow.
        if length > 63 {
            return None;
        }
        let label = query.get(at..at + length)?;
        labels.push(String::from_utf8(label.to_vec()).ok()?.to_lowercase());
        at += length;
    }

    // The type and the class follow the name.
    at += 4;
    if query.len() < at {
        return None;
    }

    Some((labels.join("."), at - 12))
}

/// A reply to `query`, carrying `held` if there is one.
fn stub_reply(query: &[u8], question: usize, held: Option<Ipv4Addr>) -> Vec<u8> {
    let mut reply = Vec::with_capacity(query.len() + 16);

    // The identifier, copied.
    reply.extend_from_slice(&query[..2]);
    // A response, authoritative, echoing the query's rd and offering
    // recursion -- which is what an upstream resolver's reply looks
    // like. NXDOMAIN where the name is not the one name this stub has.
    let rd = u16::from(query[2]) << 8 & RD;
    let rcode = if held.is_some() { NOERROR } else { NXDOMAIN };
    reply.extend_from_slice(&(QR | AA | RA | rd | rcode).to_be_bytes());
    reply.extend_from_slice(&1_u16.to_be_bytes());
    reply.extend_from_slice(&u16::from(held.is_some()).to_be_bytes());
    reply.extend_from_slice(&0_u16.to_be_bytes());
    reply.extend_from_slice(&0_u16.to_be_bytes());

    // The question, restated as it arrived.
    let question_bytes = &query[12..12 + question];
    reply.extend_from_slice(question_bytes);

    if let Some(address) = held {
        // The owner name written out in full rather than as a pointer,
        // which is what this crate's own server does too.
        let name = &question_bytes[..question - 4];
        reply.extend_from_slice(name);
        // Type A, class IN.
        reply.extend_from_slice(&1_u16.to_be_bytes());
        reply.extend_from_slice(&1_u16.to_be_bytes());
        reply.extend_from_slice(&UPSTREAM_TTL.to_be_bytes());
        reply.extend_from_slice(&4_u16.to_be_bytes());
        reply.extend_from_slice(&address.octets());
    }

    reply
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
