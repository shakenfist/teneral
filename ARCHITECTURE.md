# Architecture

**This describes the intended shape of the system. The binding
store at the middle of it, the control plane over it, two front-ends
-- DHCPv4 on a socket per interface, and DNS on a UDP socket and a
TCP listener per interface -- and the datapath that creates those
sockets inside a network namespace are built; the remaining
front-ends are not yet.** The plan that builds the rest, and the
research spikes that gate it, are in
[docs/plans/PLAN-teneral-implementation.md](docs/plans/PLAN-teneral-implementation.md).

## The idea

DHCP, DNS, TFTP and an instance metadata service are all the same
shape of problem: *a request arrives from an identified client on
a known interface, and the answer is determined by that client's
identity.* They are conventionally four services, each holding its
own idea of who is who. Teneral makes them four front-ends over
one store.

## The layers

```
    DHCPv4      DNS      TFTP     HTTP metadata     <- front-ends
      \          |        |         /
       \         |        |        /
        +--------+--------+-------+
                     |
              the binding store                     <- layer 0
                     |
        +--------+--------+-------+
       /                           \
  socket per interface      socket in a netns       <- datapaths
  (home, flat networks)     (Shaken Fist, Neutron)
```

**The binding store** is the authoritative mapping from
`(network, interface) x client identity` to a set of facts. Client
identity is the union of the things a client presents: MAC,
client-id, DUID/IAID, user-class, vendor-class. Facts are
addresses, hostnames, lease state, protocol options, and arbitrary
key-to-content blobs. Everything else in the system is a
projection of this, which is why it is keyed by network from the
first commit rather than acquiring that key later.

It exists, as the `teneral-store` crate: SQLite behind an
asynchronous trait, holding networks, attachments, address ranges,
bindings and leases, with the event log that gives the control
plane's cursor a total order. It also holds the zones a network
publishes, the records configured in them and the resolvers it
forwards to, which arrived with the DNS front-end that consumes
them -- and the tokens a consumer authenticates with. Every write
names the actor that made it -- a token, a local peer, or a named
part of the daemon -- on both the event and the row. It also holds
the value a network answers a DHCPv4 option with, for the seven
codes an operator can configure, parsed and refused on the way in so
that whatever writes the bytes cannot be handed a value it could
not write, and the names a network sends to a resolver instead of
answering out of its own zone, which is the one exception a zone's
authority is carved by. Both arrived with the front-ends that read
them. Content blobs are still deferred to the layer that will
consume them. See
[docs/binding-store.md](docs/binding-store.md).

**The front-ends** each turn a wire request into a lookup and a
lookup result back into a wire response. They share socket
plumbing and nothing else. A front-end holds no per-network state
of its own; if it needs to remember something, that belongs in the
store.

The first exists, as the `teneral-dhcp` crate: DHCPv4, in three
layers -- `wire` for bytes, `decide` for the questions it asks of the
store and the leases it writes, and `datapath` for the sockets -- so
that everything which decides what a client is told sits above the
only part the repository's tests cannot reach. It serves DISCOVER,
REQUEST, DECLINE, RELEASE and INFORM on the interfaces `teneral serve`
is told to, answering each client from the network that claimed the
interface the request arrived on, with the nine options a client that
asked for nothing was measured receiving, derived from the store's
lease time and the interface itself, and the values the network has
configured for the seven codes an operator may set, two of which
replace a derived option. It does not serve BOOTP-only clients,
relayed requests or any option outside those seven and the derived
ones. Its `datapath` also holds the namespace module both front-ends
create their sockets through, which is where it belongs because this
is the crate that already owned the sockets and the word `root`. It
depends on the store and not on the control plane. See
[docs/dhcpv4.md](docs/dhcpv4.md).

The second exists, as the `teneral-dns` crate: a `ZoneHandler` over
the store rather than a zone kept in memory, so a query is a store
read and there is no cache to go stale, with one catalog per network
and the socket a datagram arrived on as what picks it. It answers
forward queries for a network's own names -- an address, an alias or a
text record an operator wrote, a binding's host name, and the name a
client asked to be called -- with an authoritative NXDOMAIN for a name
inside a zone that nothing holds and an empty answer with the zone's
SOA for a type a held name does not carry. It forwards what no zone of
the network covers to that network's own upstream resolvers, refuses
the rest where a network has none, and answers PTR for the arrival
interface's own prefix without ever forwarding one. One exception runs
the other way: a name an operator listed as forwarded, and every name
beneath it, goes to the resolvers that row names instead of being
answered out of the zone it sits in, which is the only path by which a
name inside a network's own name space leaves the box. It depends on
the store and not on the control plane. See
[docs/dns.md](docs/dns.md). TFTP and the metadata service are not
built.

The daemon opens that front-end's sockets: one UDP socket and one TCP
listener per interface an operator named, bound to that interface's
own address *and to its name*, and handed to the server already bound
-- which is the seam the namespace datapath uses, a socket created
inside a namespace and given to a runtime outside it. Naming the
interface is what lets two served interfaces hold the same address in
one namespace, which is this project's whole case: two sockets on one
address and port are a conflict unless each names a different
interface, and the name decides the egress too where two equally
specific routes cover one prefix
(`sock-same-address-port-needs-bindtodevice`). Serving DNS alone needs
`CAP_NET_BIND_SERVICE` and nothing else, which is strictly less than
the DHCPv4 front-end needs, there being no socket below the IP layer
here; a namespaced interface adds `CAP_SYS_ADMIN` for either
front-end, which is what `setns` takes. The DNS counters on the
diagnostics are the daemon's, because the front-end does not depend on
the control plane that reports them.

A failure is bounded by the network it happened on rather than by the
process. A socket that can no longer be read closes that network's
sockets -- both front-ends' -- and the daemon goes on serving the
rest, because one process holding hundreds of networks cannot treat
one link's failure as the whole machine's. When no served network is
left it stops, and exits non-zero, which is the point at which the
process-wide statement becomes true again.

**The datapaths** are how a request reaches a front-end. There is
one design, with a variation: a socket per interface, created
inside a network namespace where one exists. Home networks have no
namespaces; Shaken Fist and Neutron's DHCP agent both put each
network in its own. A socket created in a namespace keeps serving
that namespace after the process moves away, which is what lets a
single process serve networks whose addresses overlap. That was the
assumption the whole design rested on, and it was confirmed
experimentally on 2026-11-21: the measurement is the
`netns-socket-bound-at-creation`, `netns-setns-moves-thread` and
`netns-held-fd-keeps-namespace` rows in
[docs/provenance.md](docs/provenance.md).

The variation is built. An interface is named
`[<namespace>/]<ifname>`, a bare name meaning the namespace `root`,
which is the one that is not entered. One thread per namespace enters
it and stays, creates every socket that namespace needs and hands out
the descriptors, and goes on answering the question a socket cannot
answer -- the address and prefix an answer is derived from,
which the kernel answers about the asking thread's namespace rather
than about any socket. `setns` is therefore never called on a runtime
worker, and the interface is shaped so that no caller can run code
inside a namespace at all. The sockets a forwarded DNS query leaves
by are created there too, because one configured resolver address
names as many resolvers as there are namespaces. A namespace holding
several interfaces is served, and so is a mix of that with a
namespace holding one; what is not served is a namespace that appears
or disappears while the daemon runs. See
[docs/namespaces.md](docs/namespaces.md).

A flow-based datapath (OpenFlow packet-in, or tc-bpf keyed on
ifindex) was considered and is not planned. It would serve only
Neutron's non-default `dhcp` L2 extension, and OVN already
occupies that design space.

**The control plane** is an API, not a configuration file. Config
files, a database watcher and an operator's user interface are all
interchangeable clients of the same API, and the API is the only
way into the store. It exists, as the `teneral-api` crate: a
protobuf schema, a server over any binding store, and the client a
consumer links, speaking length-delimited messages over one Unix
socket. It serves the ten resources the store holds -- the five it
began with, the zones, records and resolvers that are the names a
network publishes, the values a network answers a DHCPv4 option
with and the names it sends to a resolver instead of answering --
the three ways a consumer learns an address, the
watch primitive with its snapshot, resume and named resyncs, the
diagnostics, and the operator's own operations -- tokens and minting
an epoch. It does not serve content blobs, which the store does not
hold, nor the forward and reverse records a binding or a lease
projects, which are computed per query and so have nothing to write
and no event of their own. Its own listener is a Unix socket and it
listens on no TCP port -- the daemon does, where it was asked to serve
DNS, and that listener belongs to the front-end rather than to this
layer. The `teneral` binary is a thin daemon around it.
See [docs/control-api.md](docs/control-api.md).

No front-end serves a browser from this repository. This repository
is teneral's core libraries; the home IPAM is a separate product in
its own repository, built from them, and the binary that serves the
web interface is that product's. It links the client crate and is a
consumer of the API like any other, with no privileged path into the
store -- which a user interface in another repository cannot acquire
even by accident, since it has no access to the store's crate.

Human identity comes from an authenticating reverse proxy, which
terminates TLS, runs the OIDC flow and forwards the authenticated
user as request headers -- the arrangement the `private-ci`
conductor dashboard runs. Those headers are evidence only because
the proxy is the only thing that can reach the listener, so a
listener that trusts them is separate from one that trusts a bearer
token, and it is not this repository's socket: that one trusts its
file mode and its tokens, and nothing else. The listener behind the
proxy belongs to the home IPAM's binary. Which networks an
identity arriving that way may touch is not decided yet; the
authorisation stays in teneral, because it is the
only component that knows what a network is.

The API carries a watch/subscribe primitive, because a consumer
needs to learn which address a given client was assigned, and to
be told when the store's view of it changes.
Shaken Fist today assigns the address itself and parses dnsmasq's
lease file only to police the result, repairing a disagreement by
killing the process -- so what it lacks is not discovery but any
way to ask what the server believes, or to correct it.

## Why this shape

dnsmasq is one process per network for two reasons, both
properties of its architecture rather than of the protocols, and
both measured rather than assumed -- see
[docs/provenance.md](docs/provenance.md). Its configuration is
global state parsed at startup: a `dhcp-range` change needs a
restart, where a hosts file is re-read on SIGHUP. And its lease
table has no network dimension, so it cannot hold a lease of one
address for two networks at once -- the lease file's five fields
name an expiry, a MAC, an address, a hostname and a client id, and
nothing names a network.

Keying the store by `(network, identity)` removes the second,
which is the one that cannot be worked around from outside; an API
instead of a file removes the first. Note what is not a reason:
two networks using `10.0.0.0/24` can share a namespace perfectly
well, one socket can serve both, and the kernel answers ARP on the
interface a request arrived on, so each client still reaches its
own gateway. Per-network namespaces are how the consumers already
build their networks, not something teneral needs in order to tell
two networks apart. Memory safety is a bonus of the implementation
language, not the reason for the project.

## Related documents

- [docs/control-api.md](docs/control-api.md) -- the control plane
  as built: the transport, the capabilities, every operation and
  the watch stream's contract.
- [docs/binding-store.md](docs/binding-store.md) -- layer zero as
  built: the schema and its keys, the lease lifecycle and its
  durability point, the history and its bound, and the diagnostics.
- [docs/dhcpv4.md](docs/dhcpv4.md) -- the DHCPv4 front-end as
  built: which messages are answered, where each option comes from,
  how to run it, and what its parser refuses and why.
- [docs/dns.md](docs/dns.md) -- the DNS front-end as built: what is
  answered authoritatively and what is forwarded, the zone and what is
  derived from it, the lifetimes and why they differ, how to run it,
  and the limits.
- [docs/namespaces.md](docs/namespaces.md) -- the datapath both
  front-ends create their sockets through: how a namespace is named,
  the thread that owns it, which questions have to be asked inside
  it, the capability set, and what it refuses.
- [docs/provenance.md](docs/provenance.md) -- where each behaviour
  came from, and the licence reason that matters.
- [docs/differential-rig.md](docs/differential-rig.md) -- how a
  behaviour gets measured and kept, and how a case in the corpus is
  tied to the row it is evidence for.
- [docs/plans/](docs/plans/) -- what is being built, in what
  order, and what is deliberately excluded.
- [AGENTS.md](AGENTS.md) -- the invariants that follow from this
  shape.
