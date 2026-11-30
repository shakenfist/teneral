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
//! The sockets are created here and handed to the server already
//! bound, which is the seam this shape exists for: creating a socket
//! inside a network namespace and giving it to a runtime outside is
//! then a change to [`bind_udp`] and [`bind_tcp`] and to nothing else.
//! Nothing below this module ever creates a socket.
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
//! entirely. See [`bind_udp`].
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

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use socket2::{Domain, Protocol, Socket, Type};

use teneral_api::DnsCounters;
use teneral_dhcp::datapath::{self, Interfaces};
use teneral_dns::hickory_server::Server;
use teneral_dns::hickory_server::net::runtime::Time;
use teneral_dns::hickory_server::proto::op::ResponseCode;
use teneral_dns::hickory_server::proto::rr::{LowerName, Name};
use teneral_dns::hickory_server::server::{Request, RequestHandler, ResponseHandler, ResponseInfo};
use teneral_dns::hickory_server::zone_handler::Catalog;
use teneral_dns::{Prefix, catalog_for};
use teneral_store::{BindingStore, SqliteStore};

use crate::cli::ServeArgs;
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
    /// One server per served interface, each owning that interface's
    /// UDP socket, TCP listener and the tasks reading them.
    servers: Vec<Served>,
}

/// One served interface's server, and the name to report it by.
struct Served {
    /// The interface, for the line a failure is reported on.
    ifname: String,
    /// The server, holding the sockets and the catalog.
    server: Server<Counting>,
}

impl Service {
    /// Stop serving, and wait for every socket to be closed.
    ///
    /// Returns only when each server's tasks have ended, which is when
    /// its sockets are closed and its handle on the store is given
    /// back. A server whose socket had already failed says so here:
    /// that is the one place this daemon learns of it, because
    /// hickory owns the read loops and reports a failed socket only to
    /// whoever waits for them.
    pub async fn stop(self) {
        for mut served in self.servers {
            if let Err(error) = served.server.shutdown_gracefully().await {
                log(&format!(
                    "a socket DNS was served on for {} had already stopped: {error}",
                    served.ifname
                ));
            }
        }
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
) -> Result<Option<Service>, Failure> {
    if args.dns_interface.is_empty() {
        return Ok(None);
    }

    named_once("--dns-interface", &args.dns_interface)?;

    let mut servers = Vec::with_capacity(args.dns_interface.len());
    for ifname in &args.dns_interface {
        servers.push(serve_on(store, ifname, args.dns_port, counters).await?);
    }

    Ok(Some(Service { servers }))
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
    ifname: &str,
    port: u16,
    counters: &Arc<DnsCounters>,
) -> Result<Served, Failure> {
    let namespace = datapath::UNNAMESPACED;
    let owner = store
        .interface_owner(namespace, ifname)
        .await
        .map_err(|error| format!("asking which network has claimed {ifname}: {error}"))?;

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
        .ok_or_else(|| format!("the network {network} claims {ifname} and no longer exists"))?;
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
    let facts = Interfaces::open()
        .and_then(|interfaces| interfaces.facts(ifname))
        .map_err(|error| format!("serving DNS on {ifname}: {error}"))?;
    let prefix = Prefix::new(facts.address(), facts.prefix_length())
        .map_err(|error| format!("serving DNS on {ifname}: {error}"))?;

    let bindings = Arc::clone(store) as Arc<dyn BindingStore>;
    let catalog = catalog_for(&bindings, network, facts.address(), prefix)
        .await
        .map_err(|error| format!("serving DNS on {ifname}: {error}"))?;

    let suffixes = zones
        .iter()
        .map(|zone| zone.suffix.clone())
        .collect::<Vec<String>>();
    let handler = Counting::new(catalog, Arc::clone(counters), network, &suffixes)
        .map_err(|error| format!("serving DNS on {ifname}: {error}"))?;

    let address = SocketAddr::from((facts.address(), port));
    let udp =
        bind_udp(address, ifname).map_err(|error| format!("serving DNS on {ifname}: {error}"))?;
    let tcp =
        bind_tcp(address, ifname).map_err(|error| format!("serving DNS on {ifname}: {error}"))?;

    let mut server = Server::new(handler);
    server.register_socket(udp);
    server.register_listener(tcp, TCP_IDLE, TCP_QUEUED_REPLIES);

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
        server,
    })
}

/// The distinct names a network forwards, in the order the store
/// returned them.
///
/// Distinct, because a name sent to two resolvers is two rows and one
/// exception: a line that named it twice would read as two names
/// leaving where one does.
fn forwarded_names(forwarded: &[teneral_store::ForwardName]) -> Vec<&str> {
    let mut names: Vec<&str> = Vec::new();

    for row in forwarded {
        if names.last() != Some(&row.name.as_str()) {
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

/// The UDP socket a served interface answers on.
///
/// Bound to the interface's own address rather than to the wildcard,
/// which is what keeps one network's answers to one network's link:
/// a wildcard socket would answer a query that arrived on any
/// interface from this interface's catalog.
///
/// And bound to the interface *by name*, which the module comment
/// explains and the lab measured: two served interfaces may hold the
/// same address, and two sockets on one address and port are a
/// conflict only where they name the same interface or no interface at
/// all. It decides the egress as well, which matters for exactly the
/// same configuration -- two equally specific routes for one prefix,
/// where an unbound socket's reply leaves by whichever the kernel
/// reached first.
///
/// Created here and then handed to the runtime, which is the seam a
/// namespace needs: entering a network namespace is a per-thread
/// operation around a bare `bind`, and an `async` bind inside the
/// runtime has no thread a caller can enter one on. The standard
/// library cannot express this order -- its `bind` creates and binds
/// in one call, where an interface has to be named on a socket that
/// exists and is not yet bound -- which is the whole of why `socket2`
/// is a dependency of this binary.
fn bind_udp(address: SocketAddr, ifname: &str) -> std::io::Result<tokio::net::UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.bind_device(Some(ifname.as_bytes()))?;
    socket.bind(&address.into())?;
    socket.set_nonblocking(true)?;

    tokio::net::UdpSocket::from_std(socket.into())
}

/// The TCP listener a served interface answers on.
///
/// The first listening TCP socket in this tree, and it is here because
/// a resolver without TCP fails on an answer that does not fit a
/// datagram -- in the field rather than in a test. Bound to the
/// interface's own address and to its name for the reasons
/// [`bind_udp`] is, and created the same way for the same reason.
fn bind_tcp(address: SocketAddr, ifname: &str) -> std::io::Result<tokio::net::TcpListener> {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
    socket.bind_device(Some(ifname.as_bytes()))?;
    socket.bind(&address.into())?;
    socket.listen(TCP_BACKLOG)?;
    socket.set_nonblocking(true)?;

    tokio::net::TcpListener::from_std(socket.into())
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

    use super::{Claim, Counted, ResponseCode, claimed_by, counted};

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
