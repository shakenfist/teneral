//! Serving DNS, when the daemon was asked to.
//!
//! Absent `--dns-interface` this module does nothing at all and the
//! daemon is exactly what it is without it: no socket is bound, no
//! port is held, and nothing here runs. Naming the interfaces is
//! deliberate for the reason the DHCP front-end's are -- a process
//! that bound the protocol's port because somebody wrote a row would
//! have turned a configuration write into a privileged action.
//!
//! Serving DNS alone needs `CAP_NET_BIND_SERVICE` and nothing else.
//! There is no socket below the IP layer here and so no `CAP_NET_RAW`,
//! which is worth saying because it is strictly less than the DHCP
//! front-end needs: a query arrives from a client that already has an
//! address, so an ordinary datagram socket answers it.
//!
//! # The socket carries the network
//!
//! One catalog per served interface, built for the network that
//! claimed that interface. An interface belongs to exactly one network
//! and the store refuses a second claim on it, so there is no
//! name-to-network lookup anywhere on the path from a datagram to a
//! zone: the socket a query arrived on *is* the network it is answered
//! from. That is a stronger isolation story than the DHCP front-end's,
//! where one decider serves every socket and the network is a
//! parameter it is passed.
//!
//! The sockets are created inside the namespace the interface is in,
//! on the thread that is in it, and reach this module already bound:
//! [`bind_udp`] and [`bind_tcp`] register them with the runtime and
//! create nothing. The namespace is not confined to that hand-over,
//! though -- every read that follows the calling thread's namespace
//! rather than the socket's has to be asked of that thread as well,
//! and so does every socket a *forwarded* query leaves by, which
//! [`NamespaceSockets`] is what hands the front-end.
//!
//! Each socket is bound to its interface by name as well as by
//! address, and the lab is what established that it has to be. Two
//! networks may legitimately be numbered identically -- the case this
//! whole project exists for -- so two served interfaces in one
//! namespace may both hold `10.0.0.1`, and two sockets on one address
//! and port are a conflict unless each names a different interface.
//! Without that the second interface's bind fails with `EADDRINUSE`
//! and the daemon refuses to start, which the lab measured before
//! this existed. Naming the interface fixes the egress
//! too: with two equally specific routes for one prefix, a reply sent
//! from an unbound socket leaves by whichever route the kernel reached
//! first, which for one of the two networks is the wrong link
//! entirely. See [`Namespace::datagram`], which is where that order
//! and the reasons for it are stated.
//!
//! # What is refused, and when
//!
//! An interface named on the command line that no network has claimed
//! is a refusal to start, naming it, exactly as it is for DHCP: a
//! daemon that bound port 53 and then answered nothing on it would
//! leave every client on that link resolving nothing against a server
//! that was listening. So is an interface with no address to derive a
//! prefix from, and so is a zone this daemon cannot build an answer
//! from -- the store accepts a suffix up to the wire limit and an
//! SOA's mail box is that suffix with eleven more octets in front of
//! it, so a very long suffix is configurable and not serveable. The
//! refusal names the zone. Leaving it out of the catalog instead would
//! be a zone an operator created, that the API lists, and that
//! silently answers nothing.
//!
//! # What the startup line is for
//!
//! One line per served interface, naming the network that claimed it,
//! the namespace it is attached under, the address and prefix derived
//! from it, the zones it publishes, how many upstream resolvers it
//! forwards to and whether it accepts the names clients ask for. That
//! is the whole of where an answer comes from, made visible, and it is
//! the first thing to read when a query was answered with something
//! nobody expected.
//!
//! # Stopping
//!
//! Each served interface is a server owning its own tasks, and they
//! are told to stop and waited for rather than cancelled with the
//! runtime: a task holds a handle on the store, so a store dropped
//! while one was still answering would be a daemon blocked on a thread
//! something was still using.
//!
//! # A server that stops by itself
//!
//! The library reports a dead socket only to whoever awaits the
//! server, so each served interface is two servers -- one for its UDP
//! socket, one for its TCP listener -- each awaited by a task of its
//! own. One server per socket, because a server's wait ends only when
//! *every* socket it owns has ended: a UDP socket that died beside a
//! TCP listener that had not would be noticed by nobody. A server
//! that ends when nobody asked it to stop is a failure, and it stops
//! the daemon, naming the interface, the network and the protocol, as
//! the DHCPv4 front-end does for its socket: a daemon that hands out
//! leases naming itself as the resolver while no resolver is running
//! is worse than one that stopped. A requested stop is not one.

use std::io;
use std::net::{SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::JoinHandle;

use teneral_api::DnsCounters;
use teneral_dhcp::datapath::{Namespace, Namespaces};
use teneral_dns::hickory_server::Server;
use teneral_dns::hickory_server::net::runtime::Time;
use teneral_dns::hickory_server::proto::op::ResponseCode;
use teneral_dns::hickory_server::proto::rr::{LowerName, Name};
use teneral_dns::hickory_server::server::{Request, RequestHandler, ResponseHandler, ResponseInfo};
use teneral_dns::hickory_server::zone_handler::Catalog;
use teneral_dns::{Prefix, UpstreamSockets, catalog_for};
use teneral_store::{BindingStore, SqliteStore};

use crate::cli::{ServeArgs, ServedInterface};
use crate::networks::{Networks, Serving};
use crate::serve::{log, named_once};

type Failure = Box<dyn std::error::Error>;

/// How long a TCP connection may sit idle before it is closed.
///
/// A query over TCP is a query whose answer did not fit a datagram, so
/// the connection exists for one exchange and a few seconds is
/// generous for it. The bound is what stops a peer that connects and
/// says nothing from holding a task and a buffer indefinitely, which
/// on the first listening TCP socket in this tree is the exposure
/// worth bounding.
const TCP_IDLE: Duration = Duration::from_secs(5);

/// How many replies may be queued for one TCP connection at once.
///
/// A count of messages rather than octets. A client sends one query at
/// a time on a connection and waits for its answer, so anything above
/// a handful is slack; the number's job is to stop a peer that has
/// stopped reading from costing unbounded memory.
const TCP_QUEUED_REPLIES: usize = 32;

/// The suffix every IPv4 reverse name ends in.
///
/// Held here as well as in the DNS crate, and for a different purpose:
/// there it is what a reverse zone's name is built from, and here it
/// is the one name space an answer may be authoritative for without
/// any zone of this network's covering it. See [`Counting`].
const REVERSE_NAME_SPACE: &str = "in-addr.arpa.";

/// The sockets this daemon serves DNS on, and how to stop them.
pub struct Service {
    /// Told once, read by every task.
    stop: watch::Sender<bool>,
    /// One task per server: two for every served interface.
    tasks: Vec<JoinHandle<()>>,
}

/// One served interface's servers, before they are being watched.
struct Served {
    /// The served interface.
    ifname: String,
    /// The namespace it is served in.
    namespace: String,
    /// The network that claimed it.
    network: String,
    /// The server answering on the UDP socket.
    udp: Server<Handler>,
    /// The server answering on the TCP listener.
    tcp: Server<Handler>,
}

/// Which server a report is about.
///
/// Built where every part of it is known, which is one server at a
/// time in [`start`]: the transport belongs to a socket rather than
/// to an interface, so an instance built alongside the sockets would
/// have to carry a placeholder in that field until it was replaced.
struct Label {
    /// The served interface.
    ifname: String,
    /// The namespace it is served in, which is what says which `eth0`
    /// a line naming one is about.
    namespace: String,
    /// The network that claimed it.
    network: String,
    /// The transport of the socket the server owns.
    transport: &'static str,
}

impl Service {
    /// Stop serving, and wait for every socket to be closed.
    ///
    /// Returns only when each server's task has ended, which is when
    /// its sockets are closed and its handle on the store is given
    /// back.
    pub async fn stop(self) {
        // A send with no receivers left means every task has already
        // returned, which is the outcome being asked for.
        let _ = self.stop.send(true);

        for task in self.tasks {
            // A task that panicked has already said so on its own
            // account, and there is nothing to do about it now.
            let _ = task.await;
        }
    }
}

/// Wait on one server, and say so when it ends without being asked to.
///
/// Ending is the server's tasks having all returned. Whether they
/// returned with an error is no part of the judgement: the library
/// treats a socket closed under it as an error and a listener that
/// stops accepting as an ordinary return, and either one means this
/// interface is no longer answered on that transport.
async fn watch_server(
    mut server: Server<Handler>,
    label: Label,
    serving: Serving,
    mut stop: watch::Receiver<bool>,
) {
    // A receiver of this task's own, so that waiting on it leaves the
    // handle free to report with.
    let mut network_stopped = serving.stopping();

    tokio::select! {
        ended = server.block_until_done() => {
            let how = match ended {
                Ok(()) => "ended".to_owned(),
                Err(error) => format!("failed: {error}"),
            };

            log(&format!(
                "the {} server DNS was served on for {} in the namespace {} in the network {} \
                 {how}; DNS can no longer be served on it, so this network's sockets are closed \
                 rather than handing out leases that name a resolver which does not answer, and \
                 the daemon goes on serving its other networks",
                label.transport, label.ifname, label.namespace, label.network
            ));

            serving.lost();
        }
        // The daemon asked, or this network was lost through another
        // of its sockets, or the service was dropped without being
        // stopped, which is the same request made less politely.
        _ = asked_to_stop(&mut stop, &mut network_stopped) => {
            if let Err(error) = server.shutdown_gracefully().await {
                log(&format!(
                    "the {} server DNS was served on for {} in the namespace {} in the network \
                     {} had already stopped: {error}",
                    label.transport, label.ifname, label.namespace, label.network
                ));
            }
        }
    }
}

/// Wait until this server is to be stopped, by either of the two that
/// may ask: the daemon, or the loss of the network it answers for.
async fn asked_to_stop(asked: &mut watch::Receiver<bool>, network: &mut watch::Receiver<bool>) {
    tokio::select! {
        _ = asked.wait_for(|stopped| *stopped) => {}
        _ = network.wait_for(|stopped| *stopped) => {}
    }
}

/// Bind sockets for each interface named, and start answering on them.
///
/// `None` when no interface was named, which is the case in which this
/// daemon is what it was before DNS existed.
pub async fn start(
    store: &Arc<SqliteStore>,
    args: &ServeArgs,
    counters: &Arc<DnsCounters>,
    namespaces: &mut Namespaces,
    networks: &Arc<Networks>,
) -> Result<Option<Service>, Failure> {
    if args.dns_interface.is_empty() {
        return Ok(None);
    }

    named_once("--dns-interface", &args.dns_interface)?;

    let mut served = Vec::with_capacity(args.dns_interface.len());
    for ServedInterface { namespace, ifname } in &args.dns_interface {
        // A namespace that cannot be entered is a refusal to start
        // that names it, for the reason an interface no network has
        // claimed is one: the alternative is a daemon holding port 53
        // on that link and resolving nothing on it.
        let entered = namespaces.enter(namespace).map_err(|error| {
            format!("serving DNS on {ifname} in the namespace {namespace}: {error}")
        })?;
        served.push(serve_on(store, &entered, ifname, args.dns_port, counters).await?);
    }

    // Watched only once every interface has been bound, so that a
    // refusal to start leaves nothing running to be stopped.
    let (stop, _) = watch::channel(false);
    let mut tasks = Vec::with_capacity(served.len() * 2);

    for Served {
        ifname,
        namespace,
        network,
        udp,
        tcp,
    } in served
    {
        // One registration for the interface and a view of it for
        // each of its servers: two transports are two sockets of one
        // network, and a network is not lost twice for being served
        // on both.
        let serving = networks.serving(&network);

        for (server, transport) in [(udp, "UDP"), (tcp, "TCP")] {
            tasks.push(tokio::spawn(watch_server(
                server,
                Label {
                    ifname: ifname.clone(),
                    namespace: namespace.clone(),
                    network: network.clone(),
                    transport,
                },
                serving.clone(),
                stop.subscribe(),
            )));
        }
    }

    Ok(Some(Service { stop, tasks }))
}

/// Check one interface, build its network's catalog, bind its sockets,
/// and say what it will answer from.
///
/// Everything in the line this logs is read here rather than
/// remembered: the network from the attachment, the zones and the
/// resolvers from that network, and the address and prefix from the
/// interface itself.
async fn serve_on(
    store: &Arc<SqliteStore>,
    entered: &Arc<Namespace>,
    ifname: &str,
    port: u16,
    counters: &Arc<DnsCounters>,
) -> Result<Served, Failure> {
    let namespace = entered.name();
    let owner = store
        .interface_owner(namespace, ifname)
        .await
        .map_err(|error| {
            format!(
                "asking which network has claimed {ifname} in the namespace {namespace}: {error}"
            )
        })?;

    let network = match claimed_by(owner.as_ref().map(|attachment| attachment.network.as_str())) {
        Claim::By(network) => network,
        Claim::Unclaimed => {
            return Err(format!(
                "no network has claimed the interface {ifname} in the namespace {namespace}; \
                 attach it before asking this daemon to serve DNS on it"
            )
            .into());
        }
    };

    let view = store
        .read()
        .await
        .map_err(|error| format!("reading the store: {error}"))?;
    let configured = view
        .network(network)
        .await
        .map_err(|error| format!("reading the network {network}: {error}"))?
        .ok_or_else(|| {
            format!(
                "the network {network} claims {ifname} in the namespace {namespace} and no \
                 longer exists"
            )
        })?;
    let zones = view
        .zones(network)
        .await
        .map_err(|error| format!("reading the zones of the network {network}: {error}"))?;
    let resolvers = view.upstream_resolvers(network).await.map_err(|error| {
        format!("reading the upstream resolvers of the network {network}: {error}")
    })?;
    // Read here only to say so in the line below. Which names a
    // network excepts from its own zones is routing, so the catalog
    // reads it for itself when it is built; what this read is for is
    // the operator, because a row written while the daemon is running
    // has no handler until the daemon restarts -- the same bound the
    // zone list and the resolver list have -- and the one way to find
    // out whether the daemon knows about a row is to be told what it
    // started with.
    let forwarded = view.forward_names(network).await.map_err(|error| {
        format!("reading the forwarded names of the network {network}: {error}")
    })?;
    drop(view);

    // The interface and the catalog before the sockets, so that an
    // interface nothing can be derived from and a zone no answer can
    // be built from are both refused without a port having been bound.
    // Asked of the namespace, because the kernel answers this one
    // about whichever namespace the asking thread is in and this one
    // is the daemon's.
    let facts = entered.facts(ifname).map_err(|error| {
        format!("serving DNS on {ifname} in the namespace {namespace}: {error}")
    })?;
    let prefix = Prefix::new(facts.address(), facts.prefix_length()).map_err(|error| {
        format!("serving DNS on {ifname} in the namespace {namespace}: {error}")
    })?;

    let bindings = Arc::clone(store) as Arc<dyn BindingStore>;
    // The forwarders in this catalog create their upstream sockets
    // through this, so that a forwarded query leaves by the namespace
    // it arrived in. One of these per served interface and one
    // namespace handle behind all of them: `Namespaces::enter` is what
    // makes the handle per namespace, and the handle is the whole of
    // what decides where a socket is made.
    let sockets = Arc::new(NamespaceSockets(Arc::clone(entered))) as Arc<dyn UpstreamSockets>;
    let catalog = catalog_for(&bindings, network, facts.address(), prefix, &sockets)
        .await
        .map_err(|error| {
            format!("serving DNS on {ifname} in the namespace {namespace}: {error}")
        })?;

    let suffixes = zones
        .iter()
        .map(|zone| zone.suffix.clone())
        .collect::<Vec<String>>();
    let handler =
        Counting::new(catalog, Arc::clone(counters), network, &suffixes).map_err(|error| {
            format!("serving DNS on {ifname} in the namespace {namespace}: {error}")
        })?;

    let address = SocketAddrV4::new(facts.address(), port);
    let udp = bind_udp(entered, ifname, address).map_err(|error| {
        format!("serving DNS on {ifname} in the namespace {namespace}: {error}")
    })?;
    let tcp = bind_tcp(entered, ifname, address).map_err(|error| {
        format!("serving DNS on {ifname} in the namespace {namespace}: {error}")
    })?;

    let handler = Handler(Arc::new(handler));
    let mut udp_server = Server::new(handler.clone());
    udp_server.register_socket(udp);
    let mut tcp_server = Server::new(handler);
    tcp_server.register_listener(tcp, TCP_IDLE, TCP_QUEUED_REPLIES);

    log(&format!(
        "serving DNS on {ifname} in the namespace {namespace}: network {network}, \
         address {}/{}, zones [{}], {} upstream resolvers, forwarded names [{}], \
         client names {}, udp and tcp on port {port}",
        facts.address(),
        facts.prefix_length(),
        suffixes.join(", "),
        resolvers.len(),
        // Named rather than counted, which the zones are too and for
        // the same reason: these are the names this network sends out
        // of its own name space, so an operator reading this line is
        // reading the whole of what leaves, and a name that is not
        // here is a name this daemon is answering itself.
        forwarded_names(&forwarded).join(", "),
        if configured.accept_client_names {
            "accepted"
        } else {
            "refused"
        },
    ));

    Ok(Served {
        ifname: ifname.to_owned(),
        namespace: namespace.to_owned(),
        network: network.to_owned(),
        udp: udp_server,
        tcp: tcp_server,
    })
}

/// The distinct names a network forwards, in the order the store
/// returned them.
///
/// Distinct, because a name sent to two resolvers is two rows and one
/// exception: a line that named it twice would read as two names
/// leaving where one does.
///
/// Every name held is searched rather than only the last, for the
/// reason the catalog's own grouping of these rows searches: the store
/// returns them ordered by name and so already adjacent, and a
/// comparison against the last would have been correct while
/// depending on an `ORDER BY` the read does not promise anybody. A
/// handful of rows make the search free.
fn forwarded_names(forwarded: &[teneral_store::ForwardName]) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();

    for row in forwarded {
        if !names.contains(&row.name.as_str()) {
            names.push(&row.name);
        }
    }

    names
}

/// How many connections may be waiting to be accepted at once.
///
/// The runtime accepts as fast as it is polled and a query over TCP is
/// a rare thing here, so this is a cushion against a burst rather than
/// a tuning parameter. It exists at all because naming the interface
/// means binding and listening by hand, where the standard library's
/// `TcpListener::bind` would have chosen a backlog itself.
const TCP_BACKLOG: i32 = 128;

/// The UDP socket a served interface answers on, registered with the
/// runtime.
///
/// Bound to the interface's own address rather than to the wildcard,
/// which is what keeps one network's answers to one network's link: a
/// wildcard socket would answer a query that arrived on any interface
/// from this interface's catalog. And bound to the interface *by
/// name*, which the module comment explains and the lab measured.
///
/// Created by the thread inside the interface's namespace, which is
/// where the order a socket is created in lives and why; what arrives
/// here is a bound descriptor. The two are separate steps because this
/// half needs a runtime context and that half must not have one: a
/// thread that has entered a namespace is deliberately outside the
/// runtime, so a descriptor is what crosses between them.
fn bind_udp(
    entered: &Namespace,
    ifname: &str,
    address: SocketAddrV4,
) -> Result<tokio::net::UdpSocket, Failure> {
    let bound = entered.datagram(ifname, address)?;

    Ok(tokio::net::UdpSocket::from_std(std::net::UdpSocket::from(
        bound,
    ))?)
}

/// The TCP listener a served interface answers on, registered with the
/// runtime.
///
/// The first listening TCP socket in this tree, and it is here because
/// a resolver without TCP fails on an answer that does not fit a
/// datagram -- in the field rather than in a test. Bound to the
/// interface's own address and to its name for the reasons
/// [`bind_udp`] is, created in the same namespace by the same thread,
/// and registered here for the same reason.
fn bind_tcp(
    entered: &Namespace,
    ifname: &str,
    address: SocketAddrV4,
) -> Result<tokio::net::TcpListener, Failure> {
    let bound = entered.listener(ifname, address, TCP_BACKLOG)?;

    Ok(tokio::net::TcpListener::from_std(
        std::net::TcpListener::from(bound),
    )?)
}

/// One namespace's socket thread, as the DNS front-end asks for
/// upstream sockets.
///
/// The front-end is handed this rather than the handle itself, and the
/// reason is the layer diagram: the namespace thread lives in the
/// DHCPv4 crate beside the rest of the datapath, and the two
/// front-ends are peers over the store rather than one over the other.
/// The daemon already depends on both, so the join belongs here, and
/// it is two calls long.
///
/// Both halves are the split every socket in this daemon is created
/// by: the descriptor is made on the thread inside the namespace, and
/// registering it with the runtime happens here, where there is a
/// runtime to register it with.
struct NamespaceSockets(Arc<Namespace>);

impl UpstreamSockets for NamespaceSockets {
    fn datagram(&self, local: SocketAddr) -> io::Result<tokio::net::UdpSocket> {
        // The errno is carried through rather than flattened: the
        // resolver picks its own source port and re-asks on
        // `EADDRINUSE`, which it can only do if the refusal still says
        // so.
        let created = self.0.outbound_datagram(local)?;

        tokio::net::UdpSocket::from_std(std::net::UdpSocket::from(created))
    }

    fn stream(
        &self,
        server: SocketAddr,
        bind: Option<SocketAddr>,
    ) -> io::Result<tokio::net::TcpSocket> {
        let created = self.0.outbound_stream(server, bind)?;

        Ok(tokio::net::TcpSocket::from_std_stream(
            std::net::TcpStream::from(created),
        ))
    }
}

/// Which network a query arriving on a served interface may be
/// answered from.
///
/// Carries the name rather than answering yes, so that a caller cannot
/// go on to answer from a name this did not approve: the network a
/// catalog is built for is the network every answer on that socket
/// comes from, and the one failure this whole project is shaped around
/// is one network's answer leaving by another's interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Claim<'a> {
    /// The named network has claimed this interface.
    By(&'a str),
    /// No network has claimed it, so there is no network to answer
    /// from.
    Unclaimed,
}

/// Judge one interface's claim, as the store reported it.
///
/// A separate function for the reason the DHCP front-end's arrival
/// judgement is one: the code around it opens sockets the build
/// container may not open, so a branch left inside it is a branch no
/// test can reach.
fn claimed_by(owner: Option<&str>) -> Claim<'_> {
    match owner {
        Some(network) => Claim::By(network),
        None => Claim::Unclaimed,
    }
}

/// What one answered query is counted as.
///
/// The three partition every answer, which is what makes the
/// diagnostics' three counters add up to the queries that reached a
/// socket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Counted {
    /// Answered from this network's own name space, without the query
    /// leaving the box.
    Locally,
    /// Answered authoritatively for a name outside this network's own
    /// name space, which cannot happen and is the alarm.
    FromAnotherNetwork,
    /// Handed to this network's upstream resolvers.
    Forwarded,
    /// Refused: outside every zone of a network that forwards nowhere.
    Refused,
}

/// Read one answer as one of the four.
///
/// The `aa` bit is what separates an answer this daemon made from one
/// it relayed: every zone handler of ours is a primary, so hickory
/// sets it on everything they answer -- including a denial and
/// including a SERVFAIL -- and clears it on everything the forwarder
/// answers. A refusal is read from the response code instead, because
/// that is the answer a network with no upstream resolvers gives for a
/// name outside its zones and it carries no `aa`.
///
/// `ours` is whether the query name falls inside this network's own
/// name space. It is consulted only for an authoritative answer,
/// because that is the only answer that could have come from another
/// network's data: a forwarded answer came from an upstream and a
/// refusal came from nothing at all.
///
/// The single-label guard is the one case that is answered locally and
/// carries no `aa`, hickory treating the root as external, so a name
/// of one label counts as answered locally rather than as forwarded.
/// Counting it as forwarded would make the counter lie about exactly
/// the rule that query never leaving the box is the point of.
fn counted(labels: usize, authoritative: bool, code: ResponseCode, ours: bool) -> Counted {
    match (code, authoritative, ours) {
        (ResponseCode::Refused, _, _) => Counted::Refused,
        (_, true, false) => Counted::FromAnotherNetwork,
        (_, true, true) => Counted::Locally,
        (_, false, _) if labels == 1 => Counted::Locally,
        (_, false, _) => Counted::Forwarded,
    }
}

/// The catalog of one served interface, counting what it answered.
///
/// The counters are the daemon's rather than the DNS crate's, because
/// a front-end does not depend on the control plane and the
/// diagnostics are served by the control plane. This is where the two
/// halves meet, which is why the wrapper is here and not there.
struct Counting {
    /// The network's catalog, which answers everything.
    catalog: Catalog,
    /// Where the counts go.
    counters: Arc<DnsCounters>,
    /// The network this catalog was built for, for the line an alarm
    /// is reported on.
    network: String,
    /// The names this network may answer authoritatively for: the
    /// suffix of every zone it publishes, and the reverse name space.
    ///
    /// The reverse half is in the list because a reverse answer cannot
    /// have come from another network's data whatever it says: the
    /// zone for this interface's own prefix was built with this
    /// network and this prefix, and the private spaces outside it are
    /// denied from no network's data at all. So the forward suffixes
    /// are the whole of what an answer could wrongly be authoritative
    /// for, and this is the list the alarm compares a query against.
    ///
    /// What it cannot catch is two networks publishing the *same*
    /// suffix, which is the ordinary case here: an answer out of the
    /// wrong one of those names a name this list holds. Catching that
    /// would mean a second store read per query to check the answer
    /// against, and what this counter is for is the mistake that is
    /// actually available to make -- a catalog paired with the wrong
    /// socket.
    authoritative_for: Vec<LowerName>,
}

impl Counting {
    /// A catalog that counts, for `network` publishing `suffixes`.
    ///
    /// Fails where a suffix the store holds is not a name, which
    /// cannot happen for a suffix the store accepted and is reported
    /// rather than skipped: a suffix left out of this list would make
    /// every answer from that zone read as an answer from another
    /// network.
    fn new(
        catalog: Catalog,
        counters: Arc<DnsCounters>,
        network: &str,
        suffixes: &[String],
    ) -> Result<Self, Failure> {
        let mut authoritative_for = Vec::with_capacity(suffixes.len() + 1);
        for suffix in suffixes {
            let parsed: Name = suffix
                .parse()
                .map_err(|error| format!("the zone {suffix:?} is not a name: {error}"))?;
            authoritative_for.push(LowerName::new(&parsed));
        }
        let reverse: Name = REVERSE_NAME_SPACE
            .parse()
            .map_err(|error| format!("{REVERSE_NAME_SPACE} is not a name: {error}"))?;
        authoritative_for.push(LowerName::new(&reverse));

        Ok(Self {
            catalog,
            counters,
            network: network.to_owned(),
            authoritative_for,
        })
    }

    /// Whether `name` is inside this network's own name space.
    fn ours(&self, name: &LowerName) -> bool {
        self.authoritative_for
            .iter()
            .any(|space| space.zone_of(name))
    }

    /// Count one answer, and say so when it is the one that cannot
    /// happen.
    fn count(&self, name: &LowerName, answered: &ResponseInfo) {
        let labels = usize::from(name.num_labels());

        match counted(
            labels,
            answered.authoritative,
            answered.response_code,
            self.ours(name),
        ) {
            Counted::Locally => self.counters.answered_authoritatively(),
            // Both, because it is an authoritative answer as well as
            // the alarm: the three that partition every answer stay a
            // partition, and the alarm is counted beside them.
            Counted::FromAnotherNetwork => {
                self.counters.answered_authoritatively();
                self.counters.from_another_network();
                log(&format!(
                    "the catalog serving the network {} answered authoritatively for {name}, \
                     which is outside every name space that network publishes; this is a defect \
                     in teneral rather than a misconfiguration",
                    self.network
                ));
            }
            Counted::Forwarded => self.counters.forwarded(),
            Counted::Refused => self.counters.refused(),
        }
    }
}

/// One catalog answering on both of an interface's sockets.
///
/// Shared rather than built twice, because the counts it keeps are
/// the interface's and not a socket's.
#[derive(Clone)]
struct Handler(Arc<Counting>);

#[teneral_dns::async_trait::async_trait]
impl RequestHandler for Handler {
    async fn handle_request<R: ResponseHandler, T: Time>(
        &self,
        request: &Request,
        response_handle: R,
    ) -> ResponseInfo {
        self.0
            .handle_request::<R, T>(request, response_handle)
            .await
    }
}

#[teneral_dns::async_trait::async_trait]
impl RequestHandler for Counting {
    async fn handle_request<R: ResponseHandler, T: Time>(
        &self,
        request: &Request,
        response_handle: R,
    ) -> ResponseInfo {
        let answered = self
            .catalog
            .handle_request::<R, T>(request, response_handle)
            .await;

        // The query's own name, read from the request rather than
        // from the answer: a request carrying no single query is one
        // the catalog refused without a name to count against, and
        // there is nothing to say about it beyond the refusal it
        // already counted.
        match request.request_info() {
            Ok(info) => self.count(info.query.name(), &answered),
            Err(_) => self.counters.refused(),
        }

        answered
    }
}

#[cfg(test)]
mod tests {
    use teneral_dns::hickory_server::proto::rr::Name;

    use std::sync::Arc;
    use std::time::Duration;

    use teneral_api::DnsCounters;
    use teneral_dns::hickory_server::Server;
    use teneral_dns::hickory_server::zone_handler::Catalog;
    use tokio::sync::watch;

    use super::{
        Claim, Counted, Counting, Handler, Label, ResponseCode, claimed_by, counted,
        forwarded_names, watch_server,
    };
    use crate::networks::Networks;

    /// Longer than anything here takes, and the bound that turns a
    /// wait that never ends into a failure instead of a hung run.
    const A_MOMENT: Duration = Duration::from_secs(10);

    /// One forwarded name, as the store hands one over.
    fn forwarded(name: &str, address: std::net::Ipv4Addr) -> teneral_store::ForwardName {
        teneral_store::ForwardName {
            network: "alpha".to_owned(),
            name: name.to_owned(),
            address,
            cursor: teneral_store::Cursor::presented("a-test", 1),
            written_by: "a test".to_owned(),
        }
    }

    #[test]
    fn a_name_sent_to_two_resolvers_is_named_once_however_the_rows_arrive() {
        // The store returns these ordered by name, and so adjacent,
        // which a comparison against the last name alone would have
        // been enough for. That order is not depended on: the read
        // promises it to nobody, and the catalog's own grouping of the
        // same rows searches every name it has for the same reason.
        let rows = [
            forwarded("one.lan", std::net::Ipv4Addr::new(1, 1, 1, 1)),
            forwarded("two.lan", std::net::Ipv4Addr::new(1, 1, 1, 1)),
            forwarded("one.lan", std::net::Ipv4Addr::new(9, 9, 9, 9)),
        ];

        assert_eq!(forwarded_names(&rows), vec!["one.lan", "two.lan"]);
    }

    /// A server on a loopback socket, which needs no privilege, for
    /// the network `network`.
    async fn a_running_server(network: &str) -> (Server<Handler>, Label) {
        let handler = Counting::new(
            Catalog::new(),
            Arc::new(DnsCounters::default()),
            network,
            &[],
        )
        .expect("a catalog with no zones");
        let socket = tokio::net::UdpSocket::bind("127.0.0.1:0")
            .await
            .expect("a loopback socket");
        let mut server = Server::new(Handler(Arc::new(handler)));
        server.register_socket(socket);

        let label = Label {
            ifname: "eth7".to_owned(),
            namespace: "ns-gw1".to_owned(),
            network: network.to_owned(),
            transport: "UDP",
        };

        (server, label)
    }

    #[tokio::test]
    async fn a_server_that_ends_unasked_is_reported_as_a_failure() {
        let (server, label) = a_running_server("alpha").await;
        let (_stop, stopping) = watch::channel(false);
        let networks = Networks::new();
        let serving = networks.serving("alpha");

        // Ending the server from outside is what a dead socket looks
        // like to the task awaiting it: the server's own tasks return
        // and nobody asked this one to stop.
        server.shutdown_token().cancel();

        let watching = tokio::spawn(watch_server(server, label, serving.clone(), stopping));

        tokio::time::timeout(A_MOMENT, serving.stopping().wait_for(|stopped| *stopped))
            .await
            .expect("a dead server is noticed")
            .expect("the registry is alive");
        tokio::time::timeout(A_MOMENT, watching)
            .await
            .expect("the watcher returns")
            .expect("the watcher did not panic");
    }

    #[tokio::test]
    async fn a_server_asked_to_stop_is_not_a_failure() {
        let (server, label) = a_running_server("alpha").await;
        let (stop, stopping) = watch::channel(false);
        let networks = Networks::new();
        let serving = networks.serving("alpha");

        let watching = tokio::spawn(watch_server(server, label, serving.clone(), stopping));
        stop.send(true).expect("the watcher is listening");

        tokio::time::timeout(A_MOMENT, watching)
            .await
            .expect("a requested stop completes")
            .expect("the watcher did not panic");

        assert!(
            !*serving.stopping().borrow(),
            "a requested stop was reported as a failure"
        );
        assert!(
            !networks.is_exhausted(),
            "a requested stop gave up on the network"
        );
    }

    /// Two networks, one server each: the one whose socket dies takes
    /// its own network down and nothing else. This is the whole of the
    /// change in scope -- one process now serves many networks, and
    /// one network's failure ending the others is a worse outcome than
    /// the one the rule was written to prevent.
    #[tokio::test]
    async fn one_network_losing_its_server_leaves_the_other_served() {
        let (alphas, alpha_label) = a_running_server("alpha").await;
        let (betas, beta_label) = a_running_server("beta").await;
        let (_stop, stopping) = watch::channel(false);
        let networks = Networks::new();
        let alpha = networks.serving("alpha");
        let beta = networks.serving("beta");

        alphas.shutdown_token().cancel();
        let watching_alpha = tokio::spawn(watch_server(
            alphas,
            alpha_label,
            alpha.clone(),
            stopping.clone(),
        ));
        let watching_beta = tokio::spawn(watch_server(betas, beta_label, beta.clone(), stopping));

        tokio::time::timeout(A_MOMENT, alpha.stopping().wait_for(|stopped| *stopped))
            .await
            .expect("alpha's dead server is noticed")
            .expect("the registry is alive");
        tokio::time::timeout(A_MOMENT, watching_alpha)
            .await
            .expect("alpha's watcher returns")
            .expect("alpha's watcher did not panic");

        assert!(!*beta.stopping().borrow(), "beta's server was stopped too");
        assert!(
            !networks.is_exhausted(),
            "the daemon gave up with beta still served"
        );
        assert!(!watching_beta.is_finished(), "beta's watcher returned");

        // And beta goes when beta's own server does, which is when the
        // process holds no port it answers nothing on.
        beta.lost();
        tokio::time::timeout(A_MOMENT, watching_beta)
            .await
            .expect("beta's watcher returns")
            .expect("beta's watcher did not panic");
        assert!(networks.is_exhausted(), "nothing was left to serve");
    }

    /// A network lost through one of its other sockets stops this one
    /// too, and quietly: the loss has been logged once already, and
    /// reporting it again would count the network out twice.
    #[tokio::test]
    async fn a_server_whose_network_was_lost_elsewhere_stops_with_it() {
        let (server, label) = a_running_server("alpha").await;
        let (_stop, stopping) = watch::channel(false);
        let networks = Networks::new();
        let serving = networks.serving("alpha");
        let _elsewhere = networks.serving("beta");

        let watching = tokio::spawn(watch_server(server, label, serving.clone(), stopping));
        serving.lost();

        tokio::time::timeout(A_MOMENT, watching)
            .await
            .expect("the watcher returns when its network is lost")
            .expect("the watcher did not panic");
        assert!(
            !networks.is_exhausted(),
            "beta was counted out by alpha's loss"
        );
    }

    /// Two networks, because resolving an interface to a network is
    /// exactly the dispatch this project exists to get right.
    #[test]
    fn an_interface_each_network_claimed_carries_that_network_and_no_other() {
        assert_eq!(claimed_by(Some("alpha")), Claim::By("alpha"));
        assert_eq!(claimed_by(Some("beta")), Claim::By("beta"));
    }

    #[test]
    fn an_interface_no_network_has_claimed_is_not_an_answerable_one() {
        // The refusal carries no network at all rather than a default
        // or an empty name, which is what stops a caller answering
        // from something this judgement did not approve.
        assert_eq!(claimed_by(None), Claim::Unclaimed);
    }

    #[test]
    fn an_authoritative_answer_for_our_own_name_is_counted_locally() {
        assert_eq!(
            counted(2, true, ResponseCode::NoError, true),
            Counted::Locally
        );
        // A denial and a store failure are answers this daemon made
        // too, and hickory carries `aa` on both.
        assert_eq!(
            counted(2, true, ResponseCode::NXDomain, true),
            Counted::Locally
        );
        assert_eq!(
            counted(2, true, ResponseCode::ServFail, true),
            Counted::Locally
        );
    }

    #[test]
    fn an_authoritative_answer_for_a_name_outside_our_zones_is_the_alarm() {
        // Zero in a correct system: a catalog holds one network's
        // handlers and is reached by that network's socket. One
        // non-zero reading is a catalog paired with the wrong socket.
        assert_eq!(
            counted(2, true, ResponseCode::NoError, false),
            Counted::FromAnotherNetwork
        );
    }

    #[test]
    fn a_forwarded_answer_is_counted_as_forwarded_whatever_it_says() {
        assert_eq!(
            counted(3, false, ResponseCode::NoError, false),
            Counted::Forwarded
        );
        assert_eq!(
            counted(3, false, ResponseCode::NXDomain, false),
            Counted::Forwarded
        );
    }

    #[test]
    fn a_single_label_denial_is_counted_locally_because_it_never_left() {
        // The one answer made here that carries no `aa`, hickory
        // treating the root as external. Counting it as forwarded
        // would have the counter contradict the rule.
        assert_eq!(
            counted(1, false, ResponseCode::NXDomain, false),
            Counted::Locally
        );
    }

    #[test]
    fn a_refusal_is_counted_as_one_however_it_was_reached() {
        assert_eq!(
            counted(2, false, ResponseCode::Refused, false),
            Counted::Refused
        );
        assert_eq!(
            counted(1, false, ResponseCode::Refused, false),
            Counted::Refused
        );
    }

    #[test]
    fn the_reverse_name_space_is_a_name() {
        // The constant is parsed at startup and a failure there would
        // refuse to serve an interface, so it is worth one assertion
        // that it parses at all.
        assert!(super::REVERSE_NAME_SPACE.parse::<Name>().is_ok());
    }
}
