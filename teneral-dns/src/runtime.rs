//! Where a forwarded query's socket is created, which is where the
//! query leaves from.
//!
//! # An address does not say which resolver it names
//!
//! An upstream resolver is configured as an address, and an address is
//! not an identity. Every network namespace has a loopback of its own,
//! so `127.0.0.1:53` in three namespaces is three different sockets
//! belonging to three different resolvers -- measured, with three stub
//! resolvers binding that address and port at the same instant and no
//! error between them (`netns-loopback-is-per-namespace`). What
//! decides which of them a query reaches is the namespace the *socket*
//! was created in, and nothing else: not the address, not the route
//! table the asking thread can see, not what the caller intended.
//!
//! The library's own provider creates those sockets wherever the
//! runtime happens to be polling, which is the daemon's namespace. A
//! daemon serving three networks across two namespaces was measured
//! reaching, for all three, the resolver in its own namespace, while
//! each network's own stub -- listening at exactly the address that
//! network configures -- was asked nothing at all. Stopping the
//! daemon's resolver turned that into a timeout rather than into a
//! correct answer, because there is no fallback to find: the upstream
//! path had no notion of a namespace. That is a cross-network leak,
//! and it is the class of defect this project exists to prevent.
//!
//! # So the socket is made where the query arrived
//!
//! [`UpstreamRuntime`] is a `RuntimeProvider` that creates every
//! upstream socket through [`UpstreamSockets`], which is a handle on
//! one namespace. Everything else -- the timers, the background tasks,
//! the connect itself -- is the ordinary tokio arrangement, because
//! none of it decides where a datagram goes.
//!
//! It has to be a provider rather than a socket made once, and the
//! measurement is what says so: the source port differed on every
//! query, so the resolver creates a socket per query on whichever
//! thread is answering. A pool filled at startup would have been in
//! the right namespace and would have fixed nothing, because it is not
//! what the queries use.
//!
//! # What this costs
//!
//! One channel round trip to the namespace's own thread per socket,
//! which is per query. That is the cost the datapath already accepts
//! for reading an address per DHCPv4 request. Each round trip costs one
//! system call, but how many there are is driven by the query rate
//! rather than by configuration, unlike the DHCPv4 address read; and
//! nothing bounds concurrency, because one thread serves a namespace
//! and several networks may share it. Whether that round
//! trip is material is a measurement rather than an argument.
//!
//! # The namespace is the key, and the resolvers are not
//!
//! A forwarder is built per network and several networks share a
//! namespace, so these two things are keyed differently and must stay
//! that way. The provider is per namespace: it holds no address, no
//! network name and no cache, and two networks in one namespace may
//! legitimately be handed the same one. The resolver configuration
//! stays per network, inside the forwarder, where [`crate::upstream`]
//! says why a cache two networks can reach is a cross-network answer
//! with a delay on it. Keying them the other way round would either
//! re-create the leak above or give one network another's resolvers.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use hickory_server::net::runtime::iocompat::AsyncIoTokioAsStd;
use hickory_server::net::runtime::{RuntimeProvider, Time, TokioHandle, TokioTime};
use tokio::net::{TcpSocket, TcpStream, UdpSocket};

/// How long connecting to an upstream resolver may take.
///
/// Five seconds, which is what the library (hickory 0.26.4) uses when a
/// caller names no timeout. Written out here because that constant is private to it,
/// so the alternative to restating the number was to leave the connect
/// unbounded -- which on a resolver that accepts and never answers is
/// a task per query that never ends.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// A source of sockets inside one network namespace.
///
/// Every method here creates a socket, and the namespace it is created
/// in is the only thing that decides which resolver the query on it
/// reaches. An implementation that creates its sockets on the calling
/// thread is correct only where that thread is already inside the
/// namespace the network is served in; for a daemon whose runtime
/// workers never leave their own namespace, it is the leak this module
/// opens by describing.
///
/// The sockets come back registered with the runtime rather than as
/// descriptors, because registration needs a runtime context and this
/// trait is called from one. What crosses the namespace boundary
/// underneath is still a descriptor: an implementation over a thread
/// inside the namespace creates the socket there, hands the descriptor
/// out and registers it on this side.
pub trait UpstreamSockets: Send + Sync + 'static {
    /// A datagram socket bound to `local`, created in this namespace.
    ///
    /// `local` carries the port the caller chose. A resolver picks a
    /// source port itself and re-asks on `EADDRINUSE`, so an
    /// implementation must report the kernel's own
    /// [`io::ErrorKind`] rather than flattening it: a refusal that
    /// arrives as anything else stops the retry.
    fn datagram(&self, local: SocketAddr) -> io::Result<UdpSocket>;

    /// An unconnected stream socket for reaching `server`, bound to
    /// `bind` where one was named, created in this namespace.
    ///
    /// Unconnected, because connecting is a wait and the thread that
    /// creates a socket inside a namespace does not wait. The socket
    /// goes on belonging to that namespace whatever thread connects
    /// it afterwards, which is what makes the split safe.
    fn stream(&self, server: SocketAddr, bind: Option<SocketAddr>) -> io::Result<TcpSocket>;
}

/// The runtime a forwarder's sockets are created through.
///
/// Per namespace, holding nothing network-shaped: see the module
/// comment for why that way round and not the other.
#[derive(Clone)]
pub struct UpstreamRuntime {
    /// Where every upstream socket comes from.
    sockets: Arc<dyn UpstreamSockets>,
    /// The background tasks the resolver spawns, which are the
    /// library's own business and are tracked the way it tracks them.
    handle: TokioHandle,
}

impl UpstreamRuntime {
    /// A runtime whose sockets are created by `sockets`.
    ///
    /// One per forwarder rather than one per namespace, which is about
    /// the handle rather than about the sockets: the library gives
    /// each forwarder a set of background tasks of its own, and
    /// sharing one between networks would be shared state nobody asked
    /// for. The socket source is the shared thing, and it is shared
    /// exactly as far as the namespace goes.
    pub fn new(sockets: &Arc<dyn UpstreamSockets>) -> Self {
        Self {
            sockets: Arc::clone(sockets),
            handle: TokioHandle::default(),
        }
    }
}

impl RuntimeProvider for UpstreamRuntime {
    type Handle = TokioHandle;
    type Timer = TokioTime;
    type Udp = UdpSocket;
    type Tcp = AsyncIoTokioAsStd<TcpStream>;

    fn create_handle(&self) -> Self::Handle {
        self.handle.clone()
    }

    /// Create the socket, then connect it.
    ///
    /// The creation is outside the future deliberately: it is what
    /// decides the namespace, and doing it here means a caller holding
    /// the future already holds a socket in the right one. The connect
    /// is inside, because it is the part that waits.
    fn connect_tcp(
        &self,
        server_addr: SocketAddr,
        bind_addr: Option<SocketAddr>,
        wait_for: Option<Duration>,
    ) -> Pin<Box<dyn Send + Future<Output = io::Result<Self::Tcp>>>> {
        let created = self.sockets.stream(server_addr, bind_addr);

        Box::pin(async move {
            let socket = created?;
            socket.set_nodelay(true)?;

            let connected = TokioTime::timeout(
                wait_for.unwrap_or(CONNECT_TIMEOUT),
                socket.connect(server_addr),
            )
            .await??;

            Ok(AsyncIoTokioAsStd(connected))
        })
    }

    /// Create the socket, in the namespace, and hand it straight back.
    ///
    /// The server address is not used: a datagram socket is bound and
    /// not connected here, and which resolver it reaches follows from
    /// the namespace it was created in and the routes in that
    /// namespace. The future is ready when it is returned, which is
    /// what the trait asks for -- a resolver that has to wait for a
    /// socket spends its retry budget on the wait.
    fn bind_udp(
        &self,
        local_addr: SocketAddr,
        _server_addr: SocketAddr,
    ) -> Pin<Box<dyn Send + Future<Output = io::Result<Self::Udp>>>> {
        let created = self.sockets.datagram(local_addr);

        Box::pin(async move { created })
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// A socket source that counts what it was asked for and then
    /// creates the socket where the test is running.
    ///
    /// Counting is the whole point: what the lab measured is that a
    /// socket is created per query, so a provider that asked once and
    /// kept the answer would be in the right namespace and would fix
    /// nothing.
    struct Counting {
        /// How many datagram sockets have been asked for.
        datagrams: AtomicUsize,
        /// How many stream sockets have been asked for.
        streams: AtomicUsize,
    }

    impl Counting {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                datagrams: AtomicUsize::new(0),
                streams: AtomicUsize::new(0),
            })
        }
    }

    impl UpstreamSockets for Counting {
        fn datagram(&self, local: SocketAddr) -> io::Result<UdpSocket> {
            self.datagrams.fetch_add(1, Ordering::Relaxed);

            let socket = std::net::UdpSocket::bind(local)?;
            socket.set_nonblocking(true)?;

            UdpSocket::from_std(socket)
        }

        fn stream(&self, server: SocketAddr, bind: Option<SocketAddr>) -> io::Result<TcpSocket> {
            self.streams.fetch_add(1, Ordering::Relaxed);

            let socket = match server {
                SocketAddr::V4(_) => TcpSocket::new_v4()?,
                SocketAddr::V6(_) => TcpSocket::new_v6()?,
            };

            if let Some(bind) = bind {
                socket.bind(bind)?;
            }

            Ok(socket)
        }
    }

    /// The wildcard address and an unchosen port, which is what the
    /// resolver asks for when it has picked no source port.
    fn any_local() -> SocketAddr {
        SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
    }

    /// A resolver nothing is listening at, which is enough for every
    /// assertion here: what is under test is which socket was created,
    /// not what answered.
    fn a_resolver() -> SocketAddr {
        SocketAddr::from((Ipv4Addr::LOCALHOST, 53))
    }

    #[tokio::test]
    async fn every_datagram_socket_is_asked_of_the_namespace_again() {
        let sockets = Counting::new();
        let runtime = UpstreamRuntime::new(&(Arc::clone(&sockets) as Arc<dyn UpstreamSockets>));

        let first = runtime
            .bind_udp(any_local(), a_resolver())
            .await
            .expect("a datagram socket");
        let second = runtime
            .bind_udp(any_local(), a_resolver())
            .await
            .expect("a second datagram socket");

        assert_eq!(
            sockets.datagrams.load(Ordering::Relaxed),
            2,
            "a socket per query, which is what the capture showed and what a pool would not give"
        );
        assert_ne!(
            first.local_addr().expect("a bound socket has an address"),
            second.local_addr().expect("a bound socket has an address"),
            "and two sockets rather than one handed out twice"
        );
    }

    #[tokio::test]
    async fn a_stream_socket_is_asked_of_the_namespace_before_it_is_connected() {
        let sockets = Counting::new();
        let runtime = UpstreamRuntime::new(&(Arc::clone(&sockets) as Arc<dyn UpstreamSockets>));

        // Dropped without being awaited, which is the assertion: the
        // socket exists once the future does, so the namespace has
        // already been asked before anything waits for a connect.
        let connecting = runtime.connect_tcp(a_resolver(), None, None);

        assert_eq!(
            sockets.streams.load(Ordering::Relaxed),
            1,
            "the socket is created where the namespace is, not where the connect is awaited"
        );

        drop(connecting);
    }

    #[tokio::test]
    async fn a_socket_the_namespace_refuses_is_reported_as_the_kernel_refused_it() {
        let sockets = Counting::new();
        let runtime = UpstreamRuntime::new(&(Arc::clone(&sockets) as Arc<dyn UpstreamSockets>));

        let held = runtime
            .bind_udp(any_local(), a_resolver())
            .await
            .expect("a datagram socket");
        let taken = held.local_addr().expect("a bound socket has an address");

        let refusal = runtime
            .bind_udp(taken, a_resolver())
            .await
            .expect_err("that port is held by the socket above");

        assert_eq!(
            refusal.kind(),
            io::ErrorKind::AddrInUse,
            "the resolver re-asks on this one, and only on this one"
        );
    }
}
