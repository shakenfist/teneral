# The namespace datapath

How one teneral process serves networks that live in different Linux
network namespaces: how a namespace is named, what enters it, which
questions have to be asked inside it and which do not, what privilege
that needs, and what it refuses. It is written for somebody who has
not read the plan that built it. Both front-ends use this; neither
owns it.

A namespace is where the consumers this project is for already put
their networks. Shaken Fist and Neutron's DHCP agent both give each
network a namespace of its own, which is how two networks can both
use `10.0.0.0/24` and both call their gateway `10.0.0.1`. A home
network has no namespaces at all, and serving one is unchanged by
everything on this page: an interface in no namespace of its own is
attached under the namespace `root`, and `root` is the namespace this
daemon is already in and never enters.

## Contents

- [Naming a namespace on the command line](#naming-a-namespace-on-the-command-line)
- [One thread per namespace, and nothing on a runtime
  worker](#one-thread-per-namespace-and-nothing-on-a-runtime-worker)
- [Creating a socket and registering it are two
  steps](#creating-a-socket-and-registering-it-are-two-steps)
- [Which questions are namespace-sensitive](#which-questions-are-namespace-sensitive)
- [What privilege this needs](#what-privilege-this-needs)
- [What a lost socket closes](#what-a-lost-socket-closes)
- [What is refused, and when](#what-is-refused-and-when)
- [A namespace deleted while the daemon runs is not
  detected](#a-namespace-deleted-while-the-daemon-runs-is-not-detected)
- [What a namespace costs](#what-a-namespace-costs)
- [What is not built](#what-is-not-built)

## Naming a namespace on the command line

`--dhcp-interface` and `--dns-interface` take
`[<namespace>/]<ifname>`:

```
teneral serve --store /var/lib/teneral/store.sqlite \
    --dhcp-interface ns-gw1/eth0 \
    --dhcp-interface ns-gw2/eth0 \
    --dns-interface ns-gw1/eth0 \
    --dns-interface br0
```

A bare name means the namespace `root`, so every invocation written
before this form existed still means what it meant. `root/eth0` and
`eth0` name one attachment; the bare spelling is what a log line uses
for it, and a namespaced interface is logged with both halves because
two namespaces each holding an `eth0` make an unqualified name
something an operator cannot act on.

The value is split on the first slash, and both halves are then
unambiguous, because the store refuses a slash in a namespace name
and in an interface name alike: an attachment's identity is its two
halves joined by one, so `a/b` plus `c` and `a` plus `b/c` cannot
become one event. A value with a second slash, or an empty half,
names no attachment the store could hold and is refused by the flag
rather than passed on.

**The namespace is named by whoever starts the daemon, and cannot
come from the store.** Partly because it could not: attachments are
keyed by `(namespace, ifname)` and there is no lookup by interface
name alone, so a bare `eth0` could only be resolved by a scan that
might find two answers. Mostly because it should not. Writing
configuration is not a privileged action in this system -- that is
the whole point of a control API with capabilities on it -- and which
namespace a privileged process enters is precisely a privileged
decision. An operator who can write an attachment must not thereby
choose which namespaces the daemon joins.

## One thread per namespace, and nothing on a runtime worker

`setns(CLONE_NEWNET)` moves the calling *thread*, not the process
(`netns-setns-moves-thread`), and a socket goes on serving the
namespace it was created in for as long as it is open, whatever its
creating thread does afterwards -- including exiting
(`netns-socket-bound-at-creation`). Those two measured facts are the
whole shape of this:

- The daemon starts one thread per namespace it serves, named
  `netns-<namespace>`, which the kernel truncates to fifteen octets,
  so namespaces sharing a prefix (`qdhcp-<uuid>`) are ambiguous by
  name; `/proc/<tid>/ns/net` is the reliable way to tell which thread
  is where. The thread enters the namespace and stays
  there for the daemon's life.
- Every socket that namespace needs is created on that thread, and
  the descriptors are handed out.
- `root` spawns nothing. The daemon is already in that namespace, so
  a thread would be a hop with nothing on the far side of it.
- A namespace holding several interfaces, and both front-ends serving
  in one namespace, share one thread: a handle is looked up by
  namespace name, and a second handle would be a second thread inside
  the same place.

**`setns` is never called on a runtime worker.** A worker that moved
and did not move back would silently poison every later task
scheduled onto it, and nothing would notice, because which worker a
task lands on is not something a test can fix. The defence is the
shape of the interface rather than anybody's vigilance: a caller asks
for a socket, or for an address, and is handed the answer. There is
no entry point that runs a caller's code inside a namespace, so there
is nothing to review for on the next change. The lab confirmed it in
the field by reading `/proc/<tid>/ns/net` for every thread of a
running daemon: four threads in the daemon's own namespace and
exactly one in each namespace it served.

A handle holds nothing network-shaped -- no address, no interface, no
index, no counter. A namespace holds several networks, which may
legitimately be numbered identically, so a cache in there keyed by
anything a network supplies would be the cross-network bug this
project exists to prevent, arriving by the back door.

## Creating a socket and registering it are two steps

A socket that an asynchronous runtime will read has to be registered
with that runtime, and registering needs a runtime context. The
namespace thread is deliberately outside the runtime, so the two
halves are separate: the thread creates, binds and returns an owned
descriptor, and the daemon registers it afterwards, where there is a
runtime to register it with.

The alternative was to enter the runtime on the namespace thread so
that registration could happen there. It was rejected: it puts a
runtime guard on a thread whose entire purpose is to be outside the
runtime, and it makes the registration the property of a thread that
is about to go back to blocking on its next request.

The creation order inside the namespace is itself load-bearing and is
not the order the standard library can express. A socket is created,
told which interface it serves, and only then bound, because naming
the interface after the bind does not move a socket that is already
in the port's table. That is why `socket2` is a dependency of the
datapath. Naming the interface is what lets two interfaces in one
namespace hold the same address, and it also decides the egress where
two equally specific routes cover one prefix
(`sock-same-address-port-needs-bindtodevice`).

## Which questions are namespace-sensitive

Some questions the kernel answers about whichever namespace the
*asking thread* is in, and some it answers about the socket they were
asked through. Getting that distinction wrong does not fail: it
answers, with another namespace's facts.

| Question | Asked how | Where the answer comes from |
|---|---|---|
| An interface's index, the name of an index, its hardware address | `ioctl` on a socket | The socket's namespace, for free, because the socket is in it |
| The address and prefix an answer is derived from | `getifaddrs`, which opens a netlink socket of its own for the call | The calling thread's namespace, so it must be asked on the namespace's thread |
| Where a forwarded DNS query goes | The socket the query leaves by | The namespace that socket was created in, and nothing else |
| What a datagram arrived on | `IP_PKTINFO` on the receiving socket | The socket's namespace |

**The address is read on the namespace's thread, for every request,
and not through the socket.** The cheap fix looks obvious and is
wrong. Asking the socket -- `SIOCGIFADDR` beside the three `ioctl`s
above -- would be namespace-correct for nothing, with no thread and
no channel. But an interface holding more than one IPv4 address is a
*refusal* here, naming the interface and the count, because an answer
derived from whichever address the kernel listed first is exactly the
silently wrong cross-network answer this project exists to prevent.
`SIOCGIFADDR` reports the primary address and cannot report that
there were others, so it would turn that refusal into a confident
wrong answer. So the whole list is enumerated, and it is enumerated
by a thread that is in the right place. That is why the namespace
thread does not exit after creating sockets: it stays as its
namespace's address oracle and answers over the same channel.

**A forwarded query leaves by a socket made in the arrival
namespace.** An upstream resolver is configured as an address, and an
address is not an identity: every namespace has a loopback of its
own, so `127.0.0.1:53` in three namespaces is three sockets belonging
to three different resolvers (`netns-loopback-is-per-namespace`).
What decides which of them a query reaches is the namespace its
socket was created in -- not the address, not the routes the asking
thread can see, not what the caller intended. A resolver library
creates a socket per query, on whichever thread is answering, so this
cannot be arranged by filling a pool at startup; the socket is
created through the namespace thread each time. [The DNS
front-end](dns.md#what-is-answered-and-what-is-forwarded) has the
consequence for an operator, and it was a real leak before it was
fixed: three networks naming three resolvers at one address all
reached the daemon's own.

A socket the daemon *asks* on is bound to an address and named for no
interface, which is the opposite of a socket it answers on. What such
a socket reaches follows from the routes inside the namespace, and a
namespace with no uplink has only its own loopback; naming the served
interface would put that loopback out of reach.

**An interface index is meaningful only inside its own namespace**
(`netns-ifindex-is-local`). The index is resolved on the namespace's
thread, travels with that namespace's sockets, and is never compared
with one resolved anywhere else.

## What privilege this needs

| Capability | For |
|---|---|
| `CAP_SYS_ADMIN` | `setns(CLONE_NEWNET)`, and nothing else here |
| `CAP_NET_BIND_SERVICE` | Port 67 or port 53, on a host whose unprivileged port range starts above them |
| `CAP_NET_RAW` | The `AF_PACKET` socket the DHCPv4 front-end answers a client with no address on |

`CAP_SYS_ADMIN` is not comparable to the other two. It is a broad
capability, covering mount, `pivot_root`, BPF and much else, and is
effectively root-equivalent, so a daemon that parses untrusted packets
and holds it as a file capability is a materially different proposition
from one that holds only the other two. It is needed only where a
namespaced interface is served; a deployment wanting to bound it should
look at granting it ambiently to a unit rather than on the binary.

Those three and no others, measured as a matrix at uid 1000
(`netns-capability-set`) and confirmed by running the daemon itself
with exactly them. Opening `/var/run/netns/<namespace>` needs no
privilege at all, which is why a namespace that does not exist is a
refusal rather than a permission error.

A daemon serving only interfaces under `root` needs no
`CAP_SYS_ADMIN`: it enters nothing. The capability is wanted by the
`setns` call and so by the first namespaced interface on the command
line. Packaging, and how a deployment grants these, are not decided in
this repository.

## What a lost socket closes

A failed socket closes every socket of its network, including those on
a second interface the network is served on. The scope is the network,
deliberately, and not the interface; other networks, in this namespace
or another, keep serving, and the daemon exits non-zero only when no
served network is left.

## What is refused, and when

Everything below is refused before any socket exists, because a
daemon that bound a protocol's port and then answered nothing on it
is worse than one that did not come up.

- **A namespace that does not exist**, by name, saying which file it
  looked for. A typo, or a namespace something was meant to create
  and did not, is the ordinary cause. This mirrors the existing
  refusal for an interface no network has claimed, and both flags
  make it for themselves.
- **A namespace whose name is not one ordinary path component.** A
  namespace becomes the path `/var/run/netns/<name>`, so `.`, `..`, a
  name holding a slash or a zero octet, and an empty name are
  refused where that path is built, with the name in the message.
  The store is right to call `.` and `..` legal names -- it is this
  path that gives them a second meaning, and the meaning is directory
  traversal with a plausible story.
- **The same `<namespace>/<ifname>` pair given twice**, naming the
  flag. Two namespaces each holding an `eth0` are two interfaces and
  the ordinary case here, so the check is on the pair: a genuine
  repeat is still two sockets on one port and one interface, which
  the kernel reports as a port already in use and names neither the
  flag nor the interface that caused it.
- **An interface no network has claimed in that namespace**, and an
  interface with no single address to derive an answer from. Both
  predate namespaces and both now name the namespace they were asked
  about.

The name `root` is reserved for "do not enter a namespace", which
costs a deployment that has a real namespace called `root`: its
interfaces collide with the unnamespaced ones, since an attachment is
keyed by the pair, and the store refuses the second claim naming the
holder. That is a refusal rather than a wrong answer, and the
alternative was changing an identity format every event already
carries. See [the namespace `root`](dhcpv4.md#the-namespace-root).

## A namespace deleted while the daemon runs is not detected

This one is surprising enough to say on its own. A network namespace
lives for as long as anything references it, and `ip netns delete`
only removes the name and the mount that gave it a path -- a held
descriptor keeps a deleted namespace alive with its interfaces inside
it (`netns-held-fd-keeps-namespace`), and so does a thread that is
standing in it. This daemon does not keep the descriptor it opened to
enter the namespace, but the thread standing in it and the sockets
created there hold it open just the same. So when an operator deletes a
namespace teneral is serving, the sockets go on working, the thread
goes on answering, no error is ever reported, and the daemon serves a
namespace that `ip netns list` no longer shows. A freshly created
namespace of the same name is a different namespace and is not
served; only a restart picks it up.

Detecting it is not cheap -- there is nothing to poll that says so --
and nothing in the deployments this serves today creates and destroys
namespaces under a running daemon. It is recorded rather than
mitigated, and it is the same piece of work as serving a namespace
that appears after startup.

## What a namespace costs

One thread, and about 179 kB of resident memory, measured in the lab
with a daemon serving one, two and three of them. Serving one more
*network* costs less than a resident-memory reading can resolve, so
neither axis is where the money goes: three networks across three
namespaces is an 11 MB process.

The channel round trip that reading an address costs -- one per
DHCPv4 request -- is under about 55 microseconds and the measurement
cannot tell it from zero. The arms were paired with their order
flipped between rounds, because the host accelerated through the
session and a sequential comparison attributed the whole of that to
the namespaces. A netlink socket opened inside the namespace and kept
is the alternative if that round trip ever becomes material; the
condition for taking it has not been met.

The thread answers one request at a time for every network in its
namespace, and the caller blocks a runtime worker for the round trip,
so address reads and upstream socket creation for networks sharing a
namespace queue behind one another. That couples the protocols: DHCPv4
address reads wait behind forwarded-query socket creation, whose rate
is driven by clients. More than one worker per namespace is the lever
if a measurement shows it matters. The figure above is a
single-request latency, not a throughput under concurrency; that has
not been measured.

What the store costs under this arrangement, and the figure at which
SQLite stops being the answer, are in [the binding store
page](binding-store.md#what-the-store-costs-and-when-sqlite-stops-being-the-answer).

## What is not built

**Namespaces are resolved once, at startup.** The interfaces a daemon
serves are the ones it was told about on its command line; a
namespace or an interface that appears afterwards is not served until
the daemon is restarted. The consumer that needs otherwise is a cloud
that creates and destroys networks at runtime, and serving it means
deciding how a namespace is noticed, what closes when one goes, and
what tells the daemon -- none of which should be designed against a
guess.

**There is no unit test for `setns` itself.** `make test` runs
unprivileged, with no added capabilities, in a network namespace of
its own with one interface, so there is no namespace to enter and no
privilege to enter one with. What the tests do cover is the whole
protocol around that one line -- the handle's lifecycle, that `root`
spawns nothing, every refused name, creating a socket, reading an
address, and a thread that reports its own failure -- driven by a
thread that enters nothing. The `setns` call is proved in the lab,
with a real client on the far side of it. See
[development.md](development.md).

**IPv6 is not served at all**, here or anywhere else in teneral yet.
