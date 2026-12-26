//! The thread that owns a network namespace, and what it creates
//! there.
//!
//! `setns(CLONE_NEWNET)` moves the calling *thread* rather than the
//! process, and a socket goes on serving the namespace it was created
//! in for as long as it is open -- including after the thread that
//! created it has exited. That was demonstrated with a real client
//! rather than reasoned from the manual page, and it is the whole
//! shape of this module: one thread per namespace, which enters it,
//! creates every socket that namespace needs and hands the descriptors
//! out. Nothing in the runtime needs to know a namespace exists.
//!
//! `setns` is never called on a runtime worker. A worker that moved
//! and did not move back would silently poison every later task
//! scheduled onto it, which is the one failure here no test would
//! catch, because it depends on which worker a task lands on. The
//! defence is this module's surface rather than anybody's vigilance: a
//! caller asks for a socket or for an address and is handed the
//! answer, so there is no entry point that runs a caller's code inside
//! a namespace.
//!
//! # Why the thread stays
//!
//! It is also the namespace's address oracle. `getifaddrs` answers in
//! the calling thread's namespace, and what an answer is derived from
//! is the whole list it returns: one address is an answer, none and
//! several are refusals naming the interface. Asking the socket
//! instead, through `SIOCGIFADDR`, would be namespace-correct for free
//! and would turn that refusal into a confident wrong answer -- it
//! reports the primary address and cannot say that there were others.
//! So the thread answers address questions over the same channel, at
//! the cost of a round trip per request and one live thread per served
//! namespace, both of which are bounded by what an operator
//! configured rather than by anything a client can ask for.
//!
//! # A handle holds nothing network-shaped
//!
//! A namespace holds several networks, which may legitimately be
//! numbered identically, so there is no address, no interface, no
//! index and no counter in here. Every request names the interface it
//! is about, and every answer is read for that request.
//!
//! # Creating a socket and registering it are two steps
//!
//! Both front-ends used to do the two in one call -- the datagram
//! socket's `AsyncFd::register_with_interest`, and `from_std` for the
//! pair DNS answers on -- and the second half of each needs a runtime
//! context. The thread is deliberately outside the runtime, so it
//! returns owned descriptors and registration happens on the runtime
//! afterwards. Entering the runtime on this thread instead would put a
//! runtime guard on a thread whose purpose is to be outside it, and
//! would make the registration the property of a thread that is about
//! to block on its next request.
//!
//! # Answering on a socket and asking on one are different sockets
//!
//! A socket the daemon answers on is bound to an interface by name as
//! well as by address, which is what lets two interfaces in one
//! namespace hold the same address. A socket it *asks* on -- the one a
//! forwarded DNS query leaves by -- must be neither: the resolver a
//! network forwards to is reached by whatever route exists inside the
//! namespace, and a namespace with no uplink has only its own
//! loopback. Every namespace has a loopback of its own, so one
//! configured address names as many resolvers as there are namespaces
//! (`netns-loopback-is-per-namespace`), and the namespace a socket was
//! created in is the whole of what decides which of them it reaches.
//! [`Namespace::outbound_datagram`] and [`Namespace::outbound_stream`]
//! therefore bind what the caller asked for and name no interface.

use std::ffi::OsStr;
use std::fs::File;
use std::io;
use std::net::{SocketAddr, SocketAddrV4};
use std::os::fd::{AsRawFd, OwnedFd};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver as Requests, SyncSender};
use std::thread::{self, JoinHandle};

use socket2::{Domain, Protocol, SockAddr, Socket, Type};

use crate::datapath::UNNAMESPACED;
use crate::datapath::error::{Error, Result};
use crate::datapath::interface::{self, Interfaces};
use crate::datapath::socket::{PacketSocket, UdpSocket};
use crate::wire::ServerFacts;

/// The directory a named network namespace is a file in.
///
/// The directory `ip netns` keeps them in, so that a namespace an
/// operator made is one this daemon can be pointed at.
pub(crate) const NETNS_DIRECTORY: &str = "/var/run/netns";

// One handle serves every interface in its namespace, and each of
// those is read and answered by a task of its own, so the handle
// crosses threads. Asserted here rather than discovered by the first
// caller that tries to share one.
const _: fn() = || {
    fn shared<T: Send + Sync>() {}
    shared::<Namespace>();
};

/// The namespaces this process serves, one handle each.
///
/// A namespace holds several networks and both front-ends may serve
/// interfaces in it, so a handle is looked up by name rather than
/// made per interface: a second handle for one namespace would be a
/// second thread inside it. The names are as many as an operator
/// wrote on the command line, so this is a list that is searched
/// rather than a map.
#[derive(Debug, Default)]
pub struct Namespaces {
    /// Every namespace entered so far, in the order they were named.
    entered: Vec<Arc<Namespace>>,
}

impl Namespaces {
    /// No namespace entered yet.
    pub fn new() -> Self {
        Namespaces::default()
    }

    /// The handle for `namespace`, entering it if this is the first
    /// interface to be served in it.
    ///
    /// A namespace that cannot be entered is not remembered, so a
    /// caller that reports the refusal and stops leaves nothing
    /// behind.
    pub fn enter(&mut self, namespace: &str) -> Result<Arc<Namespace>> {
        if let Some(held) = self
            .entered
            .iter()
            .find(|entered| entered.name() == namespace)
        {
            return Ok(Arc::clone(held));
        }

        let entered = Arc::new(Namespace::enter(namespace)?);
        self.entered.push(Arc::clone(&entered));

        Ok(entered)
    }
}

/// One network namespace, and the thread that is inside it.
#[derive(Debug)]
pub struct Namespace {
    /// The name an operator wrote.
    name: String,
    /// The thread inside it, and `None` for the namespace that is not
    /// entered: the daemon is already in that one, so a thread would
    /// be a hop with nothing on the far side of it.
    worker: Option<Worker>,
}

impl Namespace {
    /// Enter `namespace`, or establish that there is nothing to enter.
    ///
    /// Returns once the thread has entered it or said why it could
    /// not, so that a namespace a daemon cannot serve is a refusal
    /// before any socket exists rather than a failure on the first
    /// request.
    pub fn enter(namespace: &str) -> Result<Self> {
        if namespace == UNNAMESPACED {
            return Ok(Namespace {
                name: namespace.to_owned(),
                worker: None,
            });
        }

        let entry =
            File::open(path_of(namespace)?).map_err(|source| Error::NamespaceNotEntered {
                namespace: namespace.to_owned(),
                call: "open",
                source,
            })?;

        Ok(Namespace {
            name: namespace.to_owned(),
            worker: Some(Worker::spawn(namespace, Some(entry))?),
        })
    }

    /// The name an operator wrote for this namespace.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The address and prefix `ifname` holds, read inside this
    /// namespace.
    ///
    /// Read for each request rather than kept: an address an operator
    /// changes takes effect on the next request, and there is no
    /// second place to look when a client got an answer nobody
    /// expected.
    pub fn facts(&self, ifname: &str) -> Result<ServerFacts> {
        match &self.worker {
            None => interface::facts_of(ifname),
            Some(worker) => worker.ask(&self.name, |reply| Request::Facts {
                ifname: ifname.to_owned(),
                reply,
            }),
        }
    }

    /// A datagram socket bound to `address` on `ifname`, for a
    /// front-end whose clients already hold an address.
    ///
    /// Bound to the interface by name as well as by address, which is
    /// what lets two interfaces in this namespace hold the same
    /// address: two sockets on one address and port are a conflict
    /// only where they name the same interface or no interface at all.
    /// It decides the egress too, which matters for the same
    /// configuration -- with two equally specific routes for one
    /// prefix, an unbound socket's reply leaves by whichever the
    /// kernel reached first.
    pub fn datagram(&self, ifname: &str, address: SocketAddrV4) -> Result<OwnedFd> {
        match &self.worker {
            None => open_datagram(ifname, address),
            Some(worker) => worker.ask(&self.name, |reply| Request::Datagram {
                ifname: ifname.to_owned(),
                address,
                reply,
            }),
        }
    }

    /// A listening socket at `address` on `ifname`, bound the same way
    /// and for the same reasons as [`Namespace::datagram`].
    ///
    /// The backlog is the caller's: how many connections may wait to
    /// be accepted is a property of what is being served rather than
    /// of the namespace it is served in.
    pub fn listener(&self, ifname: &str, address: SocketAddrV4, backlog: i32) -> Result<OwnedFd> {
        match &self.worker {
            None => open_listener(ifname, address, backlog),
            Some(worker) => worker.ask(&self.name, |reply| Request::Listener {
                ifname: ifname.to_owned(),
                address,
                backlog,
                reply,
            }),
        }
    }

    /// A datagram socket bound to `local`, for asking something in
    /// this namespace a question.
    ///
    /// Named for no interface, unlike [`Namespace::datagram`], and the
    /// module comment says why: what this reaches is decided by the
    /// routes inside the namespace, which for a namespace with no
    /// uplink is its own loopback and nothing else.
    ///
    /// `local` is the caller's, port included, because the caller is
    /// the one choosing a source port -- a resolver library picks one
    /// per query and re-asks on `EADDRINUSE`, which only works if the
    /// refusal reaches it as the kernel gave it.
    pub fn outbound_datagram(&self, local: SocketAddr) -> Result<OwnedFd> {
        match &self.worker {
            None => open_outbound_datagram(local),
            Some(worker) => worker.ask(&self.name, |reply| Request::OutboundDatagram {
                local,
                reply,
            }),
        }
    }

    /// An unconnected stream socket for reaching `server` from this
    /// namespace, bound to `bind` where the caller named one.
    ///
    /// Created here and connected by the caller, which is the same
    /// split every other socket in this module is handed over by: a
    /// connect is a wait and this thread does not wait. The socket
    /// goes on belonging to this namespace whatever thread connects
    /// it, which is the property the whole module rests on.
    ///
    /// `server` is taken only for its address family, because that is
    /// the one thing the socket has to be created with and nothing
    /// here is in a position to guess it.
    pub fn outbound_stream(&self, server: SocketAddr, bind: Option<SocketAddr>) -> Result<OwnedFd> {
        match &self.worker {
            None => open_outbound_stream(server, bind),
            Some(worker) => worker.ask(&self.name, |reply| Request::OutboundStream {
                server,
                bind,
                reply,
            }),
        }
    }

    /// The sockets one interface's DHCPv4 datapath is served by.
    ///
    /// Opened, named and bound in the order the comment on
    /// [`crate::datapath::open`] gives, all of it inside this
    /// namespace, and handed back as descriptors for the runtime to
    /// register.
    pub(crate) fn sockets(&self, ifname: &str, port: u16) -> Result<Sockets> {
        match &self.worker {
            None => open_sockets(ifname, port),
            Some(worker) => worker.ask(&self.name, |reply| Request::Sockets {
                ifname: ifname.to_owned(),
                port,
                reply,
            }),
        }
    }
}

/// The descriptors one interface's DHCPv4 datapath is served by, as
/// they leave the namespace they were created in.
///
/// Two interface sockets rather than one shared between the halves:
/// each half asks its own questions through its own descriptor, which
/// costs a file descriptor and saves the halves having to agree about
/// anything.
#[derive(Debug)]
pub(crate) struct Sockets {
    /// The datagram socket, told which interface it serves and then
    /// bound.
    pub(crate) datagrams: UdpSocket,
    /// The socket a whole frame leaves by.
    pub(crate) frames: PacketSocket,
    /// The socket the receiving half asks interface questions
    /// through.
    pub(crate) receiving: Interfaces,
    /// The socket the sending half asks interface questions through.
    pub(crate) sending: Interfaces,
    /// The interface's index, which is only meaningful in this
    /// namespace.
    pub(crate) ifindex: u32,
}

/// What a handle asks the thread in its namespace for.
///
/// An enumeration rather than a function the caller supplies, which is
/// the structural half of "`setns` is never called on a runtime
/// worker": what can happen inside a namespace is this list, and a
/// caller cannot extend it.
enum Request {
    /// The address and prefix an interface holds.
    Facts {
        /// The interface it is about.
        ifname: String,
        /// Where the answer goes.
        reply: SyncSender<Result<ServerFacts>>,
    },
    /// A datagram socket bound to one address on one interface.
    Datagram {
        /// The interface the socket serves.
        ifname: String,
        /// The address and port it binds.
        address: SocketAddrV4,
        /// Where the descriptor goes.
        reply: SyncSender<Result<OwnedFd>>,
    },
    /// A listening socket at one address on one interface.
    Listener {
        /// The interface the socket serves.
        ifname: String,
        /// The address and port it binds.
        address: SocketAddrV4,
        /// How many connections may wait to be accepted.
        backlog: i32,
        /// Where the descriptor goes.
        reply: SyncSender<Result<OwnedFd>>,
    },
    /// A datagram socket for asking something in this namespace a
    /// question, bound to one address and naming no interface.
    OutboundDatagram {
        /// The address and port it binds.
        local: SocketAddr,
        /// Where the descriptor goes.
        reply: SyncSender<Result<OwnedFd>>,
    },
    /// An unconnected stream socket for reaching one server from this
    /// namespace.
    OutboundStream {
        /// The server it will be connected to, for its address family.
        server: SocketAddr,
        /// The address to bind first, where the caller named one.
        bind: Option<SocketAddr>,
        /// Where the descriptor goes.
        reply: SyncSender<Result<OwnedFd>>,
    },
    /// The sockets one interface's DHCPv4 datapath is served by.
    Sockets {
        /// The interface they serve.
        ifname: String,
        /// The port the datagram socket binds.
        port: u16,
        /// Where the descriptors go.
        reply: SyncSender<Result<Sockets>>,
    },
}

/// The thread one namespace is served by, and the channel to it.
#[derive(Debug)]
struct Worker {
    /// Taken and dropped before the join below, which is what ends the
    /// thread's loop: its receive fails once no sender is left.
    requests: Option<SyncSender<Request>>,
    /// Joined when the handle is dropped, so that a daemon which has
    /// stopped serving a namespace is not one that left a thread in
    /// it.
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    /// Start the thread, and wait for it to say whether it entered.
    ///
    /// `entry` is the open namespace file. `None` is a thread that
    /// enters nothing and answers everything else as it would inside
    /// one, which is what the tests below drive this protocol with:
    /// `setns` cannot be called where they run, and the protocol is
    /// everything around it.
    fn spawn(namespace: &str, entry: Option<File>) -> Result<Self> {
        // One request at a time, because the thread answers one at a
        // time and a caller waits for its own answer in any case.
        let (requests, incoming) = mpsc::sync_channel(1);
        let (report, entered) = mpsc::sync_channel(1);
        let name = namespace.to_owned();

        let thread = thread::Builder::new()
            .name(format!("netns-{namespace}"))
            .spawn(move || serve(&name, entry, &report, &incoming))
            .map_err(|source| Error::NamespaceNotEntered {
                namespace: namespace.to_owned(),
                call: "spawning the thread that enters it",
                source,
            })?;

        // Held from here on, so that every path out of this function
        // joins the thread rather than leaving one behind.
        let worker = Worker {
            requests: Some(requests),
            thread: Some(thread),
        };

        match entered.recv() {
            Ok(Ok(())) => Ok(worker),
            Ok(Err(refusal)) => Err(refusal),
            // Nothing in `serve` returns without reporting, so this is
            // a thread that died in a way it could not describe.
            Err(_) => Err(stopped(namespace)),
        }
    }

    /// Ask the thread for one thing, and wait for its answer.
    ///
    /// The round trip is what being in the right namespace costs. A
    /// thread that has gone is an error naming the namespace rather
    /// than a caller waiting for an answer nobody will send.
    fn ask<T>(
        &self,
        namespace: &str,
        request: impl FnOnce(SyncSender<Result<T>>) -> Request,
    ) -> Result<T> {
        let (reply, answer) = mpsc::sync_channel(1);

        match &self.requests {
            Some(requests) => requests
                .send(request(reply))
                .map_err(|_| stopped(namespace))?,
            None => return Err(stopped(namespace)),
        }

        answer.recv().map_err(|_| stopped(namespace))?
    }
}

impl Drop for Worker {
    /// The sender first and the join second. The thread's loop ends
    /// when no sender is left, so joining while this one was still
    /// held would be a wait for a thread that is waiting for us. The
    /// wait is bounded by the thread seeing the closed channel, so it
    /// is acceptable even where the last handle drops on a runtime
    /// worker.
    fn drop(&mut self) {
        drop(self.requests.take());

        if let Some(thread) = self.thread.take() {
            // A thread that panicked has already said so on its own
            // account, and there is nothing to do about it here.
            let _ = thread.join();
        }
    }
}

/// Enter the namespace, say whether that worked, and then answer until
/// the handle is dropped.
fn serve(
    namespace: &str,
    entry: Option<File>,
    report: &SyncSender<Result<()>>,
    requests: &Requests<Request>,
) {
    if let Some(entry) = entry
        && let Err(refusal) = enter(namespace, &entry)
    {
        let _ = report.send(Err(refusal));

        return;
    }

    // A handle dropped before it asked anything leaves nobody to read
    // this, which is not a failure to report.
    let _ = report.send(Ok(()));

    while let Ok(request) = requests.recv() {
        answer(request);
    }
}

/// Move this thread into the namespace `entry` names, for good.
///
/// The one call in this project that moves a thread between
/// namespaces, and the one line of this module the tests cannot
/// reach: the container they run in has no namespace to enter and no
/// capability to enter one with. It is proved in the lab instead.
fn enter(namespace: &str, entry: &File) -> Result<()> {
    // SAFETY: `setns` takes a descriptor and a flag and returns zero
    // or -1. The descriptor is borrowed from a live `File` for the
    // call and nothing else is borrowed across it.
    if unsafe { libc::setns(entry.as_raw_fd(), libc::CLONE_NEWNET) } < 0 {
        return Err(Error::NamespaceNotEntered {
            namespace: namespace.to_owned(),
            call: "setns(CLONE_NEWNET)",
            source: io::Error::last_os_error(),
        });
    }

    Ok(())
}

/// Do one request's work, and send back what it produced.
///
/// A reply nobody is waiting for is dropped: a caller that gave up has
/// already reported why it did.
fn answer(request: Request) {
    match request {
        Request::Facts { ifname, reply } => {
            let _ = reply.send(interface::facts_of(&ifname));
        }
        Request::Datagram {
            ifname,
            address,
            reply,
        } => {
            let _ = reply.send(open_datagram(&ifname, address));
        }
        Request::Listener {
            ifname,
            address,
            backlog,
            reply,
        } => {
            let _ = reply.send(open_listener(&ifname, address, backlog));
        }
        Request::OutboundDatagram { local, reply } => {
            let _ = reply.send(open_outbound_datagram(local));
        }
        Request::OutboundStream {
            server,
            bind,
            reply,
        } => {
            let _ = reply.send(open_outbound_stream(server, bind));
        }
        Request::Sockets {
            ifname,
            port,
            reply,
        } => {
            let _ = reply.send(open_sockets(&ifname, port));
        }
    }
}

/// The file that names `namespace`, or a refusal naming it.
///
/// A name has to be one ordinary path component. `.` and `..` are
/// refused here rather than in the store, which is right to call them
/// legal names -- it is this path that gives them a second meaning,
/// and the meaning is directory traversal with a plausible story. A
/// name holding a slash cannot reach the store at all, an attachment's
/// identity joining its two halves with one, and is refused here too
/// so that there is one rule rather than two.
fn path_of(namespace: &str) -> Result<PathBuf> {
    let mut components = Path::new(namespace).components();
    let one_component = matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(only)), None) if only == OsStr::new(namespace)
    );

    if !one_component || namespace.as_bytes().contains(&0) {
        return Err(Error::NamespaceNotUsable {
            namespace: namespace.to_owned(),
        });
    }

    Ok(Path::new(NETNS_DIRECTORY).join(namespace))
}

/// The error for a request to a thread that is no longer there.
fn stopped(namespace: &str) -> Error {
    Error::NamespaceStopped {
        namespace: namespace.to_owned(),
    }
}

/// Open the sockets one interface's DHCPv4 datapath is served by.
fn open_sockets(ifname: &str, port: u16) -> Result<Sockets> {
    let sending = Interfaces::open()?;
    let ifindex = sending.index_of(ifname)?;

    let datagrams = UdpSocket::open()?;
    datagrams.serve_only(ifname)?;
    datagrams.bind(port)?;

    Ok(Sockets {
        datagrams,
        frames: PacketSocket::open()?,
        receiving: Interfaces::open()?,
        sending,
        ifindex,
    })
}

/// Open a datagram socket, name the interface it serves, and bind it.
///
/// Created with `socket2` rather than with `std::net`, which cannot
/// express this order: its `bind` creates and binds in one call, where
/// an interface has to be named on a socket that exists and is not yet
/// bound. The order is the point -- naming the interface after the
/// bind does not move a socket that is already in the port's table.
fn open_datagram(ifname: &str, address: SocketAddrV4) -> Result<OwnedFd> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))
        .map_err(|source| failed("socket(AF_INET, SOCK_DGRAM)", source))?;

    bind_to(&socket, ifname, address)?;
    socket
        .set_nonblocking(true)
        .map_err(|source| failed("fcntl(O_NONBLOCK)", source))?;

    Ok(OwnedFd::from(socket))
}

/// Open a socket, name the interface it serves, bind it and listen.
///
/// Created the same way as [`open_datagram`] and for the same reason,
/// and made non-blocking after the listen rather than before it: the
/// flag is about the accepts, which cannot happen until there is a
/// queue for them to come out of.
fn open_listener(ifname: &str, address: SocketAddrV4, backlog: i32) -> Result<OwnedFd> {
    let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))
        .map_err(|source| failed("socket(AF_INET, SOCK_STREAM)", source))?;

    bind_to(&socket, ifname, address)?;
    socket
        .listen(backlog)
        .map_err(|source| failed("listen", source))?;
    socket
        .set_nonblocking(true)
        .map_err(|source| failed("fcntl(O_NONBLOCK)", source))?;

    Ok(OwnedFd::from(socket))
}

/// Open a datagram socket and bind it to one address, for asking
/// rather than for answering.
///
/// Non-blocking from the moment it leaves here, because what receives
/// it registers it with a runtime and never touches it before that.
fn open_outbound_datagram(local: SocketAddr) -> Result<OwnedFd> {
    let socket = Socket::new(family_of(local), Type::DGRAM, Some(Protocol::UDP))
        .map_err(|source| failed("socket(SOCK_DGRAM)", source))?;

    socket
        .bind(&SockAddr::from(local))
        .map_err(|source| failed("bind", source))?;
    socket
        .set_nonblocking(true)
        .map_err(|source| failed("fcntl(O_NONBLOCK)", source))?;

    Ok(OwnedFd::from(socket))
}

/// Open a stream socket of `server`'s family, bind it where the caller
/// named an address, and hand it over unconnected.
fn open_outbound_stream(server: SocketAddr, bind: Option<SocketAddr>) -> Result<OwnedFd> {
    let socket = Socket::new(family_of(server), Type::STREAM, Some(Protocol::TCP))
        .map_err(|source| failed("socket(SOCK_STREAM)", source))?;

    if let Some(bind) = bind {
        socket
            .bind(&SockAddr::from(bind))
            .map_err(|source| failed("bind", source))?;
    }

    socket
        .set_nonblocking(true)
        .map_err(|source| failed("fcntl(O_NONBLOCK)", source))?;

    Ok(OwnedFd::from(socket))
}

/// The address family a socket reaching `address` has to be created
/// with.
fn family_of(address: SocketAddr) -> Domain {
    match address {
        SocketAddr::V4(_) => Domain::IPV4,
        SocketAddr::V6(_) => Domain::IPV6,
    }
}

/// Name the interface a socket serves, and then bind its address.
fn bind_to(socket: &Socket, ifname: &str, address: SocketAddrV4) -> Result<()> {
    socket
        .bind_device(Some(ifname.as_bytes()))
        .map_err(|source| failed("SO_BINDTODEVICE", source))?;
    socket
        .bind(&SockAddr::from(address))
        .map_err(|source| failed("bind", source))?;

    Ok(())
}

/// The error for a call that reported its own failure, rather than
/// leaving it in errno for [`crate::datapath::error::syscall`] to
/// read.
fn failed(call: &'static str, source: io::Error) -> Error {
    Error::Syscall { call, source }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket as StdSocket};

    use super::*;

    /// A namespace served by a thread that entered nothing.
    ///
    /// Everything about the protocol below is driven through one of
    /// these, because the one thing this environment cannot do is
    /// enter a namespace: the build container runs unprivileged in a
    /// network namespace of its own with no `/var/run/netns` in it.
    /// What is left is the whole of the protocol around that call,
    /// which is where a handle's failures would otherwise be found by
    /// an operator.
    fn threaded(namespace: &str) -> Namespace {
        Namespace {
            name: namespace.to_owned(),
            worker: Some(Worker::spawn(namespace, None).expect("a thread with nothing to enter")),
        }
    }

    /// Whether a thread of this process answers to `name`.
    ///
    /// Through the kernel's own account of the process's threads,
    /// because by the time the question is worth asking the handle
    /// that owned the thread has been dropped and there is nothing
    /// else left to ask.
    fn thread_named(name: &str) -> bool {
        std::fs::read_dir("/proc/self/task")
            .expect("the kernel reports this process's own threads")
            .filter_map(std::result::Result::ok)
            .any(|task| {
                std::fs::read_to_string(task.path().join("comm"))
                    .is_ok_and(|comm| comm.trim_end() == name)
            })
    }

    /// The refusal every name that is not one path component gets.
    fn refuses(namespace: &str) {
        let refusal = path_of(namespace).expect_err("not a namespace this daemon will open");

        assert!(
            matches!(&refusal, Error::NamespaceNotUsable { namespace: named } if named == namespace),
            "the refusal names the namespace: {refusal}"
        );
        assert!(
            refusal.to_string().contains(&format!("{namespace:?}")),
            "and quotes it, so that a name of nothing is visible: {refusal}"
        );
    }

    #[test]
    fn the_namespace_that_is_not_entered_spawns_no_thread() {
        let namespace = Namespace::enter(UNNAMESPACED).expect("the daemon is already in it");

        assert_eq!(namespace.name(), UNNAMESPACED);
        assert!(
            namespace.worker.is_none(),
            "a thread here would be a hop with nothing on the far side of it"
        );
    }

    #[test]
    fn the_namespace_that_is_not_entered_answers_on_the_calling_thread() {
        let namespace = Namespace::enter(UNNAMESPACED).expect("the daemon is already in it");
        let facts = namespace.facts("lo").expect("loopback holds one address");

        assert_eq!(facts.address(), Ipv4Addr::LOCALHOST);
        assert_eq!(facts.prefix_length(), 8);
    }

    #[test]
    fn the_current_directory_is_not_a_namespace() {
        refuses(".");
    }

    #[test]
    fn the_parent_directory_is_not_a_namespace() {
        refuses("..");
    }

    #[test]
    fn a_name_holding_a_slash_is_not_a_namespace() {
        refuses("ns-gw1/eth0");
    }

    #[test]
    fn a_name_ending_in_a_slash_is_not_a_namespace() {
        refuses("ns-gw1/");
    }

    #[test]
    fn a_path_of_its_own_is_not_a_namespace() {
        refuses("/var/run/netns/ns-gw1");
    }

    #[test]
    fn a_name_of_nothing_is_not_a_namespace() {
        refuses("");
    }

    #[test]
    fn a_name_holding_a_zero_octet_is_not_a_namespace() {
        // The kernel reads a path up to its first zero, so this would
        // open a file nobody named.
        refuses("ns\0gw1");
    }

    #[test]
    fn a_name_that_is_one_component_is_the_file_that_names_it() {
        assert_eq!(
            path_of("ns-gw1").expect("a namespace an operator could have made"),
            Path::new("/var/run/netns/ns-gw1")
        );
    }

    #[test]
    fn a_namespace_that_is_not_one_component_is_refused_before_anything_is_opened() {
        let refusal = Namespace::enter("..").expect_err("not a namespace this daemon will open");

        assert!(
            matches!(&refusal, Error::NamespaceNotUsable { .. }),
            "refused where the path is built: {refusal}"
        );
    }

    #[test]
    fn a_namespace_that_does_not_exist_is_refused_naming_it() {
        let refusal =
            Namespace::enter("teneral-nope").expect_err("no namespace of that name exists");

        assert!(
            matches!(
                &refusal,
                Error::NamespaceNotEntered { namespace, call, .. }
                    if namespace == "teneral-nope" && *call == "open"
            ),
            "the refusal names the namespace and the call: {refusal}"
        );
        assert!(refusal.to_string().contains(NETNS_DIRECTORY));
    }

    #[test]
    fn a_thread_answers_an_address_request_over_its_channel() {
        let namespace = threaded("ask");
        let facts = namespace.facts("lo").expect("loopback holds one address");

        assert_eq!(facts.address(), Ipv4Addr::LOCALHOST);
        assert_eq!(facts.prefix_length(), 8);
    }

    #[test]
    fn a_thread_creates_a_datagram_socket_and_hands_the_descriptor_over() {
        let namespace = threaded("datagram");
        let bound = namespace
            .datagram("lo", SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
            .expect("a datagram socket at a port the kernel chose");

        // The descriptor arrives owned, which is what lets the runtime
        // register it: the thread that made it has nothing to say
        // about it any more.
        let socket = StdSocket::from(bound);
        let bound_at = socket.local_addr().expect("a bound socket has an address");

        assert_eq!(bound_at.ip(), Ipv4Addr::LOCALHOST);
        assert_ne!(bound_at.port(), 0, "the kernel chose a port and bound it");
    }

    #[test]
    fn a_thread_creates_a_listener_and_hands_the_descriptor_over() {
        let namespace = threaded("listener");
        let bound = namespace
            .listener("lo", SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0), 8)
            .expect("a listening socket at a port the kernel chose");

        let listener = TcpListener::from(bound);
        let bound_at = listener
            .local_addr()
            .expect("a bound socket has an address");

        // Connecting is how a test sees the listen rather than only
        // the bind: a socket that was bound and not listened to
        // refuses this.
        TcpStream::connect(bound_at).expect("the socket is listening, not merely bound");
    }

    #[test]
    fn a_thread_creates_an_outbound_datagram_socket_naming_no_interface() {
        let namespace = threaded("outbound");
        let bound = namespace
            .outbound_datagram(SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)))
            .expect("a datagram socket at a port the kernel chose");

        let socket = StdSocket::from(bound);
        let bound_at = socket.local_addr().expect("a bound socket has an address");

        // The wildcard address, which is what a socket that is about
        // to ask somebody a question binds: naming an interface here
        // would put the loopback out of reach, and the loopback is
        // where a namespace with no uplink keeps its resolver.
        assert_eq!(bound_at.ip(), Ipv4Addr::UNSPECIFIED);
        assert_ne!(bound_at.port(), 0, "the kernel chose a port and bound it");
    }

    #[test]
    fn an_outbound_datagram_socket_binds_the_port_the_caller_named() {
        let namespace = threaded("outbound-port");
        let first = namespace
            .outbound_datagram(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .expect("a datagram socket at a port the kernel chose");
        // Held, rather than read and dropped in one statement: a port
        // whose socket has gone is a port that is free again, and the
        // refusal below is the thing under test.
        let held = StdSocket::from(first);
        let chosen = held.local_addr().expect("a bound socket has an address");

        // Asking for a port that is taken has to fail as the kernel
        // said it did: a resolver library picks its own source port
        // and re-asks on `EADDRINUSE`, so a refusal that arrived as
        // anything else would stop it retrying.
        let refusal = namespace
            .outbound_datagram(chosen)
            .expect_err("that port is held by the socket above");

        assert!(
            matches!(
                &refusal,
                Error::Syscall { call, source }
                    if *call == "bind" && source.kind() == io::ErrorKind::AddrInUse
            ),
            "the refusal carries the kernel's own errno: {refusal}"
        );
    }

    #[test]
    fn a_thread_creates_an_outbound_stream_socket_that_is_not_yet_connected() {
        let namespace = threaded("outbound-stream");
        let socket = namespace
            .outbound_stream(SocketAddr::from((Ipv4Addr::LOCALHOST, 53)), None)
            .expect("an unconnected stream socket");

        // No peer and no local address, which is a socket that has
        // been created and nothing else: connecting it is the
        // caller's, and so is choosing which runtime waits for that.
        let stream = TcpStream::from(socket);

        assert!(
            stream.peer_addr().is_err(),
            "the socket arrives with no peer, for the caller to choose one"
        );
        assert!(
            stream
                .local_addr()
                .is_ok_and(|bound| bound.port() == 0 && bound.ip() == Ipv4Addr::UNSPECIFIED),
            "and with nothing bound, the caller having named no address"
        );
    }

    #[test]
    fn an_outbound_stream_socket_binds_the_address_the_caller_named() {
        let namespace = threaded("outbound-bind");
        let server = SocketAddr::from((Ipv4Addr::LOCALHOST, 53));
        let socket = namespace
            .outbound_stream(server, Some(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))))
            .expect("an unconnected stream socket bound to loopback");

        let bound_at = TcpStream::from(socket)
            .local_addr()
            .expect("a bound socket has an address");

        assert_eq!(bound_at.ip(), Ipv4Addr::LOCALHOST);
        assert_ne!(bound_at.port(), 0, "the kernel chose a port and bound it");
    }

    #[test]
    fn a_request_that_failed_is_reported_back_and_leaves_the_thread_serving() {
        let namespace = threaded("failing");
        let refusal = namespace
            .sockets("teneral-nope", 0)
            .expect_err("no interface of that name exists");

        assert!(
            matches!(&refusal, Error::Syscall { call, .. } if call.contains("SIOCGIFINDEX")),
            "the thread reports the kernel's own refusal: {refusal}"
        );
        namespace
            .facts("lo")
            .expect("a failed request costs the request and not the thread");
    }

    /// A thread that is gone soon enough to have been waited for.
    ///
    /// The join in `Drop` returns once the thread has left its loop,
    /// which is a moment before the kernel has finished taking its
    /// task away, so this waits for the reaping rather than for the
    /// thread. The bound is what makes a leaked thread a failure
    /// instead of a test that never ends.
    fn thread_gone(name: &str) -> bool {
        for _ in 0..200 {
            if !thread_named(name) {
                return true;
            }

            thread::sleep(std::time::Duration::from_millis(10));
        }

        false
    }

    #[test]
    fn a_handle_that_has_been_dropped_leaves_no_thread_in_its_namespace() {
        let namespace = threaded("lifetime");
        assert!(
            thread_named("netns-lifetime"),
            "the thread is serving its namespace"
        );

        drop(namespace);

        assert!(
            thread_gone("netns-lifetime"),
            "and goes once the handle that owned it has"
        );
    }

    #[test]
    fn a_handle_whose_thread_has_stopped_reports_it_rather_than_waiting() {
        let mut namespace = threaded("stopped");

        // Dropping the sender is the first half of what the handle's
        // own `Drop` does, and the only way to stand where a caller
        // stands once the thread has gone: the loop it is in ends when
        // no sender is left.
        if let Some(worker) = namespace.worker.as_mut() {
            drop(worker.requests.take());
        }

        let refusal = namespace
            .facts("lo")
            .expect_err("there is no thread left to read an address");

        assert!(
            matches!(&refusal, Error::NamespaceStopped { namespace } if namespace == "stopped"),
            "the refusal names the namespace rather than leaving a caller waiting: {refusal}"
        );
    }

    #[test]
    fn one_namespace_is_entered_once_however_many_interfaces_name_it() {
        let mut namespaces = Namespaces::new();
        let first = namespaces.enter(UNNAMESPACED).expect("a handle");
        let second = namespaces.enter(UNNAMESPACED).expect("the same handle");

        assert!(
            Arc::ptr_eq(&first, &second),
            "the registry returns one handle for one namespace; that a real namespace shares one thread is proved in the lab"
        );
    }

    #[test]
    fn a_namespace_that_cannot_be_entered_is_not_remembered() {
        let mut namespaces = Namespaces::new();

        namespaces
            .enter("teneral-nope")
            .expect_err("no namespace of that name exists");

        assert!(
            namespaces.entered.is_empty(),
            "a refusal leaves nothing behind to be served later"
        );
    }
}
