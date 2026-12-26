# The DNS front-end

What `teneral-dns` answers, what it forwards, what it refuses to do
and what each refusal costs, and how to run it. It is written for
somebody who has not read the plan that built it. The behaviour is
cited to an RFC section or a measured row in
[provenance.md](provenance.md); where this page names a row, that row
is the evidence and this page is only the summary.

The front-end serves DNS on named interfaces of one host, each in its
own network namespace or in none, answering every query from the
network that claimed the interface the query arrived on. It is
authoritative for the suffixes that network publishes and for the
reverse names of the addresses that interface serves; everything else
it either forwards to that network's own resolvers or refuses. It
reads the binding store and writes nothing at all.

It does not do DNSSEC, AAAA, zone transfer, DNS over TLS or DNS over
HTTPS, and it answers three record types in a zone: address records,
aliases and text records. Each is covered in [the limits](#the-limits)
with the reason.

## A query is a store read

`teneral-dns` is a library crate beside the store and the control API,
not a module of the `teneral` binary, for the reason the DHCPv4
front-end is one: a binary has no lib target, so nothing in its
integration tests could call it, and the differential rig has to call
whatever builds a reply. It depends on `teneral-store` for the trait
and not on `teneral-api`: a front-end is a consumer of the store, and
a dependency from the front-end onto the control plane would make the
layer diagram in
[ARCHITECTURE.md](https://github.com/shakenfist/teneral/blob/develop/ARCHITECTURE.md)
untrue.

The obvious way to serve a zone with the DNS library this is built on
is to keep an in-memory zone populated from somewhere and rebuild or
patch it as that somewhere changes. This front-end does not do that.
It implements the library's `ZoneHandler` trait itself, over a handle
on the store, so **every answer is read when the query arrives** and
there is no cache in this process at all.

Three reasons compound into that. A front-end holds no per-network
state of its own, because the failure this project is organised around
is a silently wrong answer and a stale record is exactly that failure
with no error anywhere. A lease can be revoked by one control-API call
and a lease is the shortest-lived thing published here, so a cache
would put the freshness of an authoritative answer behind the liveness
of a subscription. And the DHCPv4 front-end already answers from a
store read per request, so two front-ends with opposite caching
stories would be two sets of reasoning to maintain, one of which would
end up wrong.

The cost is a store read per query, which is measured rather than
asserted: in the lab, on two vCPUs shared with the daemon itself, a
static record answered 5025 queries a second, a binding's name 4018, a
PTR 3334, and a miss inside a zone -- which walks the whole precedence
and then builds an SOA -- 2113. An answer out of the forwarder's own
cache, which is the one cache here and is the library's, was 181943.
So the store read is the cost, and it is ample for the networks this
serves; the in-zone miss is the figure to watch if anything ever needs
tens of thousands of queries a second, and a per-network cache
invalidated by the control API's own cursor is the lever that exists
if it does. Those figures were taken on faster hardware than the
namespaced lab's; [the cost table](binding-store.md#what-the-store-costs-and-when-sqlite-stops-being-the-answer)
holds the current ones, 2930 and 1578 for the same two operations.

One query opens one view of the store and asks it two or three
questions. The view is what makes the answers agree with each other: a
reply assembled from independent reads could carry a name from before
a change and a lifetime from after it, and nothing in the bytes would
say so. If the store will not answer, the reply is SERVFAIL and the
daemon logs it, because "this name does not exist" and "I could not
find out" are different statements and only one of them is true.

What that view costs is a thread, created for the query and joined
when the answer goes out, and how many exist at once is set by the
clients rather than by the operator: the DHCPv4 front-end answers one
datagram at a time per socket and so cannot hold more views than it
serves interfaces, and this one has no such limit. The lab has
measured 81 live at once under three clients, against the 64 the
diagnostics report as the bound -- a bound that covers the control
plane's views and not these. The numbers, and the point at which they
would argue for a different store, are in [the binding store
page](binding-store.md#what-the-store-costs-and-when-sqlite-stops-being-the-answer).

### One catalog per network, and the socket is what picks it

The library's routing is positional: it walks labels off the query
name until it finds a registered entry. So a catalog holding one
network's zone handlers at their own suffixes *is* the per-network
answer, and the precedence between entries is the label walk rather
than a comparison anybody wrote.

There is no name-to-network lookup anywhere on the path from a
datagram to a zone. A socket is created per served interface, an
interface belongs to exactly one network and the store refuses a
second claim on it, so **the socket carries the network** and its
catalog is reached rather than chosen. That is a stronger isolation
story than the DHCPv4 front-end's, where one decider serves every
socket and the network is a parameter it is passed: here a handler
built for one network cannot be asked about another, because the
network is not something a caller can supply.

**The socket has to name its interface.** Two networks may legitimately
be numbered identically -- which is what this whole project exists for
-- so two served interfaces in one namespace may both hold
`10.0.0.1`, and two sockets on one address and port are a conflict
unless each names a different interface. Without that the second bind
fails with `EADDRINUSE` and the daemon refuses to start. Naming the
interface also decides the egress, which the same configuration needs:
with two equally specific routes covering one prefix, a reply from an
unbound socket leaves by whichever route the kernel reached first,
which for one of the two networks is the wrong link entirely. The row
is `sock-same-address-port-needs-bindtodevice`, and it was measured in
the lab rather than here, because the build container has one
interface.

A catalog holds five kinds of entry, and the order they are registered
in is the rule for the ones that can collide:

1. the reverse name spaces of private, shared and link-local address
   space, denied locally and never forwarded;
2. the reverse name space of the arrival interface's own prefix,
   answered from the store -- registered after the private ones so
   that it wins where the two are the same name, because its answer is
   the specific one and theirs is the catch-all;
3. one handler per zone the network publishes, at that zone's suffix;
4. one forwarder per name the network sends out of its own zones, at
   that name -- deeper than the zone it sits in, which is what lets the
   label walk reach it first;
5. the root: the single-label guard and, behind it, this network's
   forwarder -- and only where the network has upstream resolvers.

**What the catalog reads, and when.** The zone *list*, the upstream
resolvers and the forwarded names, once, when it is built; the records
inside those zones never, because each handler reads them per query. Two
consequences follow. A zone whose TTL changed, or which was removed
altogether, is answered correctly with nothing rebuilt -- the handler
reads the row per query, and a missing row is a refusal. But a zone
*added* after the daemon started has no handler until the daemon is
restarted, because the suffix it would be registered at is the one thing
a query has to be routed by before any store read can happen. The same
bound applies to an upstream resolver added or removed, which is the
root entry changing, and to a forwarded name added or removed, which is
which handler a name reaches changing: both are routing too. **A name
configured to be forwarded while the daemon is running is therefore
answered out of the zone, as though nothing had been configured, until
the daemon restarts.** The daemon's startup line names the forwarded
names it started with, which is how a daemon that knows about one is
told from a daemon that does not.

## What is answered, and what is forwarded

| A query for | Answer |
|-------------|--------|
| An address record of a name one of the network's zones publishes | The addresses, authoritatively. Where the name is an alias, the alias and then what it leads to. See [aliases and text records](#aliases-and-text-records). |
| A text record of such a name | Its character-strings, authoritatively. |
| `ANY` at such a name | Every record the name holds, which for an alias is the alias alone. |
| A type a published name does not hold | NOERROR, an empty answer section, and the zone's SOA in the authority section. See [NODATA against NXDOMAIN](#nodata-against-nxdomain). |
| A name inside one of the zones that nothing holds | An authoritative NXDOMAIN with the zone's SOA, never forwarded. |
| The SOA of a zone's apex | The derived SOA. See [the zone](#the-zone-and-what-is-derived-from-it). |
| The NS of a zone's apex | `ns.` in front of the suffix, and an address query for that name answers the address of the interface the query arrived on. See [the apex NS](#the-apex-ns). |
| A name an operator configured to be forwarded, or a name beneath one | Forwarded to the resolvers configured for that name, never answered from the zone. See [a name forwarded out of a zone](#a-name-forwarded-out-of-a-zone). |
| A PTR of an address the arrival interface serves | The name that network calls it, or an authoritative NXDOMAIN. Never forwarded either way. See [reverse queries](#reverse-queries). |
| A PTR of private, shared or link-local space the interface does not serve | An authoritative NXDOMAIN, nothing sent. |
| A name of a single label | NXDOMAIN, nothing sent. |
| Anything else, where the network has upstream resolvers | Forwarded to them, and the answer handed back with whatever lifetime the upstream gave it. |
| Anything else, where the network has none | REFUSED. |
| A zone transfer | REFUSED. |

A name a zone publishes comes from one of three places -- a static
record an operator wrote, a binding's host name, or the name a client
asked to be called -- and the precedence between them is the store's
rather than this front-end's. [binding-store.md](binding-store.md)
describes the three reads that settle it; writing the order again here
would be the one piece of reasoning that exists in two crates and is
wrong in one of them.

**Forwarding is opt-in per network, and the switch is the resolvers
themselves.** A network forwards to the upstream resolvers an operator
configured on it and to nowhere else; a network with none configured
does not forward. There is no flag beside the collection, because the
collection already says it and a flag would be a second place for one
fact to be wrong. Nothing here reads the host's own
`/etc/resolv.conf` or `/etc/hosts`: inheriting whatever the host
resolves with would make every network a resolver for whatever the
host can reach, configured by nobody.

Each resolver is reached on port 53, over UDP and TCP both, UDP first,
so that an answer which does not fit a datagram can be re-asked over
TCP rather than handed to the client truncated.

**A forwarded query leaves by the namespace it arrived in, and the
configured address does not say which resolver that is.** Every network
namespace has a loopback of its own, so `127.0.0.1:53` in three
namespaces is three sockets belonging to three resolvers
(`netns-loopback-is-per-namespace`), and the only thing that decides
which of them a query reaches is the namespace its own socket was
created in. Teneral therefore creates every upstream socket through
the thread inside the arrival interface's namespace, as it creates the
sockets it answers on -- one socket per query, because that is when the
resolver asks for one. A daemon that let the library create those
sockets would create them wherever its runtime happened to be polling,
which is the daemon's namespace rather than the network's: three
networks configured with three different resolvers at one address
would all reach the daemon's, and a resolver listening at the
configured address inside the network's own namespace would be asked
nothing. That is a cross-network leak rather than a failure to
forward, and there is no fallback behind it.

Such a socket is bound to an address and named for no interface,
unlike the sockets a query is answered on. What it reaches follows
from the routes inside the namespace, and a namespace with no uplink
has only its own loopback; naming the served interface would put that
loopback out of reach.

**One forwarder, and therefore one resolver cache, per network, never
shared.** That cache is this front-end's one piece of dangerous shared
state, because the leak it would produce is invisible to every other
mechanism here: the catalogs are per network, the handlers carry their
network as a field and the store refuses a row from another network,
and a cache behind all of that would still answer `printer.lan` in the
second network with whatever the first network's upstream said. A
split-horizon name legitimately resolves differently in two networks
-- that is most of what makes two networks two networks -- so a shared
cache is not a performance choice with a caveat, it is a cross-network
answer with a delay on it. The test that fails if it ever becomes
shared is two networks whose upstreams answer one name differently,
asked in both orders.

A forwarded query is a query this daemon asks, not one it relays: the
reference implementation was measured re-asking with its own
identifier and source port and handing back the upstream's own
lifetime (`dns-forwarded-query-is-reasked-not-relayed`), and this
front-end does the same because the library's resolver does.

### An authoritative-only network answers REFUSED

A network with no upstream resolvers is asked for `www.debian.org`.
Three answers were available: forward it anyway from somewhere, return
SERVFAIL, or return REFUSED.

REFUSED is the honest one. The daemon is not a recursive resolver for
that name and has been configured not to be. SERVFAIL claims a failure
where there is a policy, and a client retrying a SERVFAIL retries
forever; REFUSED tells a client to use another resolver, which is the
true statement. The reference implementation answers the same way in
the same configuration, with its own names still answered
authoritatively alongside (`dns-no-upstream-answers-refused`).

Such a network is not degenerate. A network that is authoritative for
nothing and recursive for nothing has no forward name it can honestly
answer, and the addresses on its own interface are still its own name
space -- which is why the reverse zone is registered whether anything
is configured or not.

## The zone, and what is derived from it

A zone is a suffix one network is authoritative for and a TTL for the
records inside it, and that is the whole of the resource. The same
suffix in another network is a different zone and the ordinary case
rather than a conflict: that is the axis names travel on.

```
teneral create-zone lab lan 600
```

Everything else an answer from a zone carries is **derived**, because
a column nobody reads is a column that can be wrong without anybody
noticing:

| What | Derived from |
|------|--------------|
| The apex's SOA names | The suffix itself. |
| The apex's NS, and its address | `ns.` in front of the suffix, and the arrival interface's address. |
| The SOA's four timers | Fixed values. |
| The SOA's serial | The store's own order. |
| Which zone publishes a name | The label walk: the most specific of the network's zones that the name falls inside. |
| The reverse name space | The arrival interface's address and mask, read from the interface. |
| A name's lifetime | Where the name came from. See [the lifetimes](#the-lifetimes). |

A network publishing both `lan` and `guest.lan` has two entries, and
`host.guest.lan` reaches the deeper one because that is the first
entry the label walk finds -- which is the same "most specific wins"
rule the store applies when it decides which zone a record was written
into, arrived at by a different mechanism rather than restated. A
*label* -- a binding's host name, or a client's -- is published under
every zone the network has, because each of those names is an answer
the daemon can honestly give and choosing one of them would depend on
row order. That is deliberately not what the DHCPv4 front-end does
with the domain-name option, where only one suffix can be sent and so
more than one zone is a refusal to choose: the two rules differ
because the questions do.

A zone's suffix may be as long as the wire allows, but an SOA's mail
box is that suffix with eleven more octets in front of it, so a very
long suffix is configurable and not serveable. The daemon refuses to
start naming the zone rather than leaving it out of the catalog, which
would be a zone an operator created, that the API lists, and that
silently answers nothing.

### The SOA

MNAME is the zone's apex itself rather than a host inside it, RNAME is
`hostmaster.` in front of the apex, and the timers are refresh 1200,
retry 180, expire 1209600 and minimum 600, at the zone's own TTL.
Those are not invented: they are the shape and the five numbers a
declared authoritative zone on the reference implementation was
observed emitting (`dns-authoritative-zone-soa-fields`), and a
measured value and an invented one cost the same while only one of
them has a row.

The SOA's MNAME is the apex and the NS record names `ns.` in front of
it, which are two names for one server. The reference implementation
builds both from one configured name, so its MNAME and the NS follow
each other (`dns-authoritative-apex-ns-follows-the-auth-server-name`,
which also corrects the reading of the SOA row above as a rule rather
than as the one configuration it measured). They are deliberately not
aligned here: nothing consumes MNAME, there being no transfer, no
secondary and no notify, and the SOA's shape is itself a measured
comparison.

Nothing secondary exists to consume a refresh or a retry, so these are
the fields of a record that has to be well-formed rather than
parameters anybody tunes. A zone that one day needs them tunable gains
columns then, driven by the consumer that asked.

### The apex NS

A zone's apex answers NS with `ns.<suffix>`, and an address query for
that name answers the address of the interface the query arrived on --
the same address option 3 and option 6 default to. Nothing is
configured and nothing can disagree: there is one host answering a
teneral zone, the daemon the query reached. A SOA answer carries the NS
in its authority section, which is the shape the reference was
measured emitting. The apex's own NS cannot be overridden, the store
holding no NS type.

The address is another matter, because `ns.<suffix>` is a name inside
the zone and four things can stand at a name. What answers there is
what decides whether the delegation this zone publishes leads back to
a server or nowhere, so the precedence is worth stating in full.

A **static record holding an address** wins, as it does for every
other name in the zone: a record an operator configured and no query
is answered from is the silent drop this project's premises start
from. A record holding **no** address does not remove the derived one
-- a text record at `ns.<suffix>` is answered for TXT and the derived
address is answered for A -- because an all-or-nothing precedence
there answers NODATA for the address while the apex goes on naming the
name, which is the lame delegation the derived record exists to avoid.
An **alias** is the one shape left alone: RFC 1034 section 3.6.2
allows nothing beside a CNAME, so the chase answers it and nothing is
added. An NS record pointing at an alias is forbidden by RFC 2181
section 10.3, and a teneral zone whose `ns.<suffix>` is an alias is
that configuration; the daemon answers it as written rather than
correcting it.

A **binding's or a client's projected name** never stands there. The
store publishes no projection at a label a zone derives a name from --
`ns` and `hostmaster`, in every zone a network publishes -- which
matters most for a network that accepts client names, where the label
arrives in option 12 of an unauthenticated DHCPv4 packet: a client
called `ns` would otherwise answer under the name the zone publishes
as its name server, and a resolver that followed the delegation would
reach the client. It is decided in the store rather than here because
a projected name is answered forwards and backwards out of one
precedence, and a front-end that held the name back only forwards
would still have handed the client the name in a PTR. The lease or
binding row still records the name the client asked for; what the
reservation changes is what is answered with, which is why it applies
to a zone published after the row was written.

A **forwarded name** at `ns.<suffix>`, and a **zone** published at it,
both take the name -- the catalog's walk reaching either in front of
the zone that derives it -- and neither write path can refuse one: the
derived name is not a row, so there is nothing for the collision rules
below to compare against. An operator who forwards or re-delegates
that name has taken the zone's own name server out of its zone, and
the delegation is lame until they stop.

The NS record itself compares with the reference implementation: a
declared zone's apex NS follows the configured server name, and a
domain it merely serves locally has no apex NS at all
(`dns-local-domain-has-no-apex-ns`). **The address does not.** The
reference publishes an apex NS naming a host inside its own zone and
then answers NXDOMAIN for that host
(`dns-authoritative-zone-does-not-answer-for-its-own-ns`), so its
delegation is lame by construction. Answering for `ns.<suffix>` is a
deliberate improvement rather than a reproduction, and the rig
compares the NS record while declaring the address divergent.

**The improvement is one-directional.** The reverse probe answers out
of what the store holds, and this name is derived from a suffix rather
than written, so a PTR for the interface's own address is an
authoritative denial unless a row happens to hold that address under
some other name. The two views of this one name disagree on purpose: a
network publishing both `lan` and `guest.lan` derives two such hosts
with an equal claim on the one address, and there is no row to break
the tie with -- which is the same thing the forward side resolves by
publishing a label under *every* zone, an answer a single reverse name
cannot give. A resolver checking a delegation forward finds the
address it needs; one checking it in reverse finds nothing. It is in
[the limits](#the-limits).

**Both reverse zones answer the apex SOA and NS with nothing.** There
is no configured suffix to derive a name from, a name borrowed from one
of the network's forward zones would be a claim nobody made, and an NS
would put an authority record in every reverse denial, where the empty
authority section is a measured comparison.

### The serial, and the way it is wrong

A SOA needs a serial. The store has a total order over every change,
so a zone's serial is a position in that order: the greatest position
among the zone's own row and the static records an operator wrote
inside it. No generator, no column, no bookkeeping, deterministic in a
test.

It is deliberately not the position of the name being asked about -- a
serial that differed between two names in one zone would not be a zone
serial at all -- and deliberately not the store's own latest position,
which moves whenever anything anywhere moves, including another
network's lease. A name projected from a lease does not move it, which
is sound because such a name is published with no cacheable lifetime,
so there is nothing a serial could invalidate.

**The bound.** A serial is thirty-two bits and a position is
sixty-four, so a store that had issued more than `u32::MAX` positions
would wrap. At a million writes a day that is something over eleven
thousand years, and the alternative -- refusing to answer at all --
would be worse than a repeated value in a field nothing reads.

**The flaw, which is worth knowing before it is discovered.** Deleting
the most recently written record in a zone *lowers* the serial again,
because the greatest position among the surviving rows is what the
serial is. A serial that goes backwards is a real protocol defect
wherever anything compares serials, and here nothing does: zone
transfer is refused, there is no secondary and there is no notify. So
this is harmless today and latent for whoever adds a secondary, and
the two fixes that would close it -- a serial column, or the store's
global cursor -- are in the master plan's *Future work* with what each
costs.

## The records

| Record | Written by | Identity |
|--------|-----------|----------|
| Static | An operator, through the API | The network, the name, the type and the data. One name legitimately holds several. |
| Forward, from a binding or a lease | **Nobody** | A projection: the network and the name. |
| Reverse, from a binding or a lease | **Nobody** | A projection: the network and the address. |

A static record is written as a whole owner name rather than as a
label relative to a zone, and a name falling inside none of the
network's zones is refused -- a record no query could reach is a
configured answer that is silently never given, which is the failure
this project is arranged against expressed as configuration.

```
teneral create-static-record lab printer.lan a 10.0.0.31
teneral create-static-record lab print.lan cname printer.lan
teneral create-static-record lab note.lan txt "hello"
```

**A projected record is computed when a query asks for it and is never
a row.** There is no API operation that creates one, and never will
be: the forward and reverse records for a client are a projection of
the binding or the lease they come from, so there is nothing to
create, nothing to update and nothing to delete, and an operation that
wrote one would let an operator state a fact about a client that the
client's own binding is the source of. It follows that such a record
has no event of its own either -- its event is the event of the
binding or the lease it derives from, which is what being a projection
means. A consumer that wants to know when a name changes watches
bindings and leases. [control-api.md](control-api.md) says the same
from the API's side.

The front-end's view of the store is read-only, which makes that
structural rather than a rule somebody remembers: a query never
creates a record, never extends a lease and never writes an event. A
write method called from `teneral-dns` does not compile.

### Aliases and text records

A static record has one of three types, and the canonical form of its
data is what the store keeps, so one record cannot be written as two
rows.

An address record's data is the dotted quad. An alias's is a target
name, lower case with no trailing dot, which is deliberately **not**
required to be inside any of the network's zones: a target outside them
is the case a chase stops at. A text record's is RFC 1035 section 5.1's
presentation form of its character-strings -- each quoted, separated by
one space, with `\` and `"` the two escapes -- so `hello`, `"hello"`
and `  hello  ` are one record, `"one" "two"` is one record holding two
strings, and `"one two"` is one holding a space
(`dns-txt-rdata-is-character-strings`). A string over 255 octets is
refused naming the bound, a record with no string is refused, and a
control character anywhere is refused rather than escaped, since a
newline in a record is how one log line becomes two.

**A name that holds an alias holds nothing else.** RFC 1034 section
3.6.2 allows no other data at a node with a CNAME, so the write path
refuses an alias at a name holding a record of another type, a record
of another type at a name holding an alias, and a second alias, each
refusal citing the section and naming the type already held. An alias
at a zone's own apex is refused by the same sentence and not by the
same read: the apex answers the two records nobody wrote, so the
collision is with the derived SOA and NS rather than with a row, and
what the write path compares against there is the suffix. An address
record or a text record at an apex is ordinary. The
precedence between sources is the other half: an alias is an operator's
record, so it wins over a binding's name and a lease's name at the same
label exactly as an address record does, and the projection is not
answered. A label an operator took with an alias or a text record is a
label a client is not told it holds.

**The chase.** A query for an address, or for any type but `CNAME` and
`ANY`, at a name holding an alias is answered with the alias and then
what it leads to, in one answer with `aa` set, with or without
recursion requested. The reference implementation does the same within
the names it holds (`dns-cname-chased-within-held-names`). Three rules
bound it:

- **Within one network's zones.** The chase reads each hop through the
  network's own probe, so a target in the other network's zone is a
  target this network does not hold, and a target on the public
  internet is the forwarder's business. Where the target is not held
  the alias comes back alone, NOERROR, not NXDOMAIN and not forwarded,
  and the resolver asks again for the target
  (`dns-cname-to-a-name-not-held-answered-alone`).
- **At most eight aliases.** A chain longer than that is answered with
  its first eight and logged naming the network, the zone, the alias,
  the target and the bound. The number is teneral's own choice: the
  reference has no small bound, chasing thirteen hops into a
  fourteen-record answer, so this is a narrowing and the corpus case
  declares it divergent so that moving the bound fails it. Eight is far
  above any real configuration, and each hop is a store read, which is
  what the bound limits.
- **A loop is answered, not refused.** The chain up to the name that
  closes it comes back with NOERROR and a log line. The reference never
  answers a loop, because a configured loop stops it starting at all
  (`dns-cname-loop-refused-at-startup`); teneral's records arrive one
  at a time over an API, so there is no moment at which the whole graph
  is in front of a validator. A truncated chain tells an operator where
  the mistake is and SERVFAIL tells them nothing.

An explicit `CNAME` query returns the alias alone and chases nothing.
An address query for a name holding only a text record is NODATA, with
the SOA in the authority section (`dns-txt-only-name-a-query-is-nodata`).
A record the store accepted that the wire cannot carry is answered
SERVFAIL with a sentence rather than left out of an answer silently.

The cost was measured and is the argument for the design. On one
worker, a static address record answered 3054 queries a second, a chase
of one hop 3085, two hops 2838 and a chase cut at the bound of eight
1817, against 1440 for a name inside a zone that nothing holds. So the
worst case the bound permits is cheaper than the authoritative NXDOMAIN
this front-end already ships. The processor was slower than the one the
figures above were taken on, which is why the comparison that means
something is between those rows and not against that table.

### A name forwarded out of a zone

Every miss inside a zone is an authoritative denial and is never
forwarded, which is the correct default and the opposite of what one
real shape needs: a certificate's challenge record is written into the
public DNS at a name *inside* a suffix the network serves locally, so a
renewal that cannot see its own challenge fails. A forwarded name is
the exception.

```
teneral create-forward-name lab _acme-challenge.lan 1.1.1.1
```

The name, and every name beneath it at label boundaries, is sent to the
resolvers configured for it instead of being answered from the zone.
One name sent to two resolvers is two rows and reaches both. The
deepest configured name covering a query wins, which is the library's
own label walk and not a matcher this front-end wrote, and a name no
row covers is denied exactly as before. It is a table beside the
upstream resolvers rather than a nullable column on them, because a
network's resolvers are where everything it is not authoritative for
goes, and a named exception that beats a zone's authority is a
different fact. Like a resolver it has no port, so the address is
reached on port 53.

What a row does *not* cover is as important. `_acme-challenge.<host>.<zone>`
is not beneath `_acme-challenge.<zone>` -- it is the same first label
under a different parent -- and is answered from the zone, so a
per-host challenge name needs a row of its own. A name that merely ends
in the same labels is not covered either
(`dns-forward-override-matches-at-label-boundaries`).

**Four names are refused on the write path**, and they are the whole
of what "an exception carved out of a zone's authority" has to mean
once a catalog routes by name.

A name inside none of the network's zones: this table's job is to
carve an exception out of a zone's authority, and which resolver a
name outside every zone goes to is a different question the table
does not answer. A name that *is* one of the zones' suffixes, which
would cover the zone entire and leave every record in it unanswerable
with nothing saying so; the refusal names the zone, because the remedy
is to stop publishing the zone. A name a record of this network
already stands at or beneath, since the forwarder is the deeper entry
and is reached in front of the zone that record is answered from. And
a name a zone of this network is published at or beneath, which is the
same walk reaching the other kind of entry: a zone deeper than the
forwarded name takes that subtree back from the forwarder, leaving the
row naming a resolver no query for those names goes to -- the renewal
this feature exists for, quietly failing for one host.

At or beneath, in both of the last two, because a forwarder takes
everything under its name and not only the name itself. Each of the
four has a mirror on the other row's own write path, or the same pair
of rows is reachable by writing them in the other order and the
refusal protects nothing; the store's own page has the matrix. With
all of them a forwarded name is strictly deeper than every zone this
network publishes and has nothing of the network's beneath it, so it
cannot collide with another catalog entry whichever order an operator
writes in. A zone published *above* an existing forwarded name is
accepted, and has to be: that is where an exception lives, and the row
goes on being the deepest entry.

A forwarded name reaches more than rows, and the write refusals above
only cover rows. A name one label deeper than the suffix --
`kettle.lan` under zone `lan` -- is exactly the shape a binding's or
a client's name projects, and the catalog routes to the forwarder
before any store read happens: that host's name leaves the box
instead of being answered out of the zone. The forwarder winning is the same precedence a record has
over a projection, explicit configuration beating a name computed per
query, and it is the same collision the write path cannot refuse for
the same reason -- the set of projected names changes with every lease,
with nothing written in the record table. An operator who wants a label
answered locally should not forward it; the derived labels above are
the two where that choice is already made.

**This is the one place a name from inside a zone leaves the box, so it
is the one with the isolation argument.** A forwarded name configured
in one network does not leave in the other, even where both publish the
same suffix: the table leads with the network, the catalog is the
socket's and each network has its own forwarder and its own cache. The
test that holds it,
`a_name_forwarded_in_one_network_is_not_forwarded_in_the_other`, gives
two networks one suffix, puts the row in one only and a recording stub
upstream behind each, and gives the second network the stub as an
ordinary upstream resolver so that its denial cannot be mistaken for
having nowhere to send. What it asserts is that the second stub was
asked nothing. The first test of the set asserts the first stub's list
of names by equality with exactly the configured name and a name
beneath it, so a third name leaving fails it, and that a sibling, the
same-first-label name under a different parent and a name the zone
holds do not.

**There is no reference behaviour to compare this against.** The
reference's per-name override beat a domain it served merely locally
and was not consulted at all once the suffix was declared a zone: the
name answered with an authoritative NXDOMAIN and the zone's SOA while
nothing reached the resolver
(`dns-forward-override-ignored-in-a-declared-zone`). A teneral zone is
a declared zone, so the evidence is the stub's record of which names it
was asked, an assertion about the datagram that left and not about the
answer that came back. In the lab the stub's list was exactly three
names and the other network's stub was asked nothing.

**A forwarded name added while the daemon runs has no handler until it
restarts**, the bound zones and resolvers already have; see [what the
catalog reads](#one-catalog-per-network-and-the-socket-is-what-picks-it).
The operation says so in its own help, and the startup line names the
forwarded names, printing an empty list rather than omitting it so that
"none" is distinguishable from an older daemon.

### The lifetimes

A record projected from a **lease** carries **TTL 0**. A record an
operator wrote -- a static record, or a binding's host name -- carries
the zone's TTL.

The argument is revocation. A name projected from a lease can stop
being true at any moment: an operator revokes the lease through the
API and the address belongs to nobody. A resolver that had cached that
name for the zone's TTL would go on answering from its cache after the
fact, and a client holding a cached answer for a revoked lease is
precisely the silent wrong answer this project is organised around. A
name an operator wrote changes only when that operator changes it, so
there is nothing to protect against and a lifetime is worth having.

A reverse answer takes the same lifetime as the forward one, and takes
it from the same answer rather than deriving it a second time, so the
two directions cannot disagree about one fact.

**Half of this is measured and half of it is teneral's own policy, and
the halves should not be confused.** The zero is observed: a name the
reference implementation serves locally is answered with TTL 0 with
`--local-ttl` unset, which is its default
(`dns-local-name-authoritative`), and a PTR for the same address is
TTL 0 too (`dns-reverse-from-a-lease-and-a-record`). The *split* is
not, and nothing measured supports it: the reference uses one lifetime
for a whole configuration rather than one per record origin -- 0 for a
locally-served domain and 600 for a declared authoritative zone -- so
a static name there is TTL 0 as well. That is absence of evidence
rather than evidence against, and the reason is structural: the
reference has no API, so it has no revocation, so it has no reason to
care which of its records can stop being true between one query and
the next. Teneral does. So the split is stated here as policy, and the
binding half of it cites no observed row because a row that claimed it
would be claiming a measurement nobody took.

## The name a client asks to be called

A DHCPv4 client may send option 12, the name it would like to be known
by, and where its network accepts that the name is published in the
network's zones. The whole of the policy is one column on the network,
`accept_client_names`, which is **off unless an operator turns it on**:

```
teneral update-network lab 43200 --accept-client-names --expected EPOCH:SEQUENCE
```

The default is the safety argument rather than caution. The name
arrives in an unauthenticated packet, so a network that accepts one
has accepted a write into its own name space from whoever is on the
link. Two deployments want opposite answers -- a home network wants a
phone's own name, because nobody will configure a reservation for it,
while a deployment that writes the name it wants into a binding should
never let a guest choose one -- and one process serves both, so the
answer is a value on the network.

A client's name is **one label**: letters, digits and hyphens, no
leading or trailing hyphen, at most 63 octets, and no dot at all. The
dot is the refusal that matters, because the zone's suffix is appended
by whatever publishes the name: a client that cannot send a dot cannot
place itself inside another network's zone, deeper in its own, or at a
zone's apex.

**It never overrides operator-written data, and never takes a name
already held.** A static record's name wins over everything, a
binding's host name wins over any lease's, and between two leases the
one that holds the name keeps it. The loser gets **no name at all** --
no `-2` suffix, no truncation -- because a client that silently became
`laptop-2.lan` is a worse outcome than a client with no name, and
because inventing a name is inventing a fact about a machine. Only a
live lease holds a name.

The precedence is applied where a name is read, so a binding
configured after a lease has taken the same name takes it back at
once, with nothing swept and nothing restarted, and a lease keeps a
record of what its client asked for even while something else holds
the name -- so the name passes to it when the holder ahead of it goes
away.

**The incumbent keeping the name is a deliberate divergence from the
reference implementation, which gives it to the newcomer.** The
reference was measured giving a contested name to the *latest*
claimant: the incumbent's lease line lost its name, the forward name
moved to the newcomer's address, a reverse lookup of the incumbent's
address became NXDOMAIN and was then forwarded upstream, **both**
clients were acknowledged with the name -- so the dispossessed one was
told it held a name it had just lost -- and nothing was logged about
any of it with DHCP and query logging both on
(`dns-client-name-collision-dispossesses-the-incumbent`).

That is a name-hijack primitive on an unauthenticated protocol: any
client on the link can take any other client's name by asking for it,
silently, and can then watch the victim's address be looked up on the
public internet. The measurement is the argument for diverging rather
than against it, and the divergence is asserted in the differential
rig rather than left undocumented. What a client is told about its own
name, and where option 12 is echoed, is
[dhcpv4.md](dhcpv4.md#the-name-a-client-asks-to-be-called).

One smaller divergence in the same direction. A name the reference has
in its DHCP hosts file with an address beside it is absent from the
zone until a lease exists for it
(`dns-dhcp-host-name-absent-without-a-lease`). Teneral's equivalent of
that file is a binding, and a binding's host name is published whether
or not the client has ever appeared -- which is most of what makes a
reservation worth configuring.

## Reverse queries

A reverse query is the one question this front-end answers that is not
about a zone an operator created. What makes it answerable is the
interface the query arrived on: an interface has an address and a
mask, so the daemon knows which addresses are the ones it serves
without anybody configuring a reverse zone. That is the same
relationship the DHCPv4 front-end has with an interface's address --
read from the kernel rather than held as state -- and the consequence
is the same: nothing in the store says which addresses are ours, so
nothing in the store can be wrong about it.

**An address inside that prefix is answered from the store and never
forwarded, whether anything holds it or not.** An address nothing
holds is an authoritative NXDOMAIN. That is stronger than either
configuration the reference implementation offers. By default it
*forwards* a reverse query for an address inside its own served prefix
that it holds no record for -- one datagram out, an NXDOMAIN back
(`dns-reverse-for-an-unheld-own-address-is-forwarded`) -- which tells
whoever the upstream is which of one's own addresses are unused, one
query at a time. Its own suppression stops that only by refusing
private reverse queries wholesale, its own prefix included
(`dns-private-reverse-forwarded-unless-refused`). This daemon needs
neither rule, because the interface tells it which addresses are its
own.

The name a reverse query gives out is a name whose own address record
is that address at that instant, because the store answers it by
putting each candidate name back through the forward rule and keeping
the first whose forward answer carries the address back. A reverse rule
of its own could answer with a name the forward rule gives to another
machine, which is a wrong answer in the direction people put into
access-control lists.

**A reverse denial carries no SOA, and that is not an oversight.** A
forward denial carries the zone's SOA because a teneral zone is a
resource an operator created, with a suffix, a TTL and a position in
the store's order to make a serial from. A reverse zone is not: nobody
configured it, there is no row for it, and so there is no suffix, no
TTL and no position. An SOA for it would be four invented facts. So a
reverse denial is an authoritative NXDOMAIN with an empty authority
section, which is also the shape the reference implementation was
measured emitting for the same question
(`dns-reverse-from-a-lease-and-a-record`).

A reverse zone can only be cut at an octet, so an interface whose
prefix is not octet-aligned is served under the enclosing zone and
every address in that zone which the interface does not actually serve
is denied authoritatively rather than forwarded. That is the
conservative half of the trade: it answers for a few addresses that are
not ours rather than asking an upstream about addresses that are. A
prefix shorter than eight bits is refused outright, because the
reverse zone derived from anything shorter would be the whole of
`in-addr.arpa`, claimed authoritatively by one interface.

## NODATA against NXDOMAIN

This is the distinction that breaks clients when it is wrong, and with
IPv6 out of this project an AAAA query for a local name is the
ordinary case rather than an edge one.

A name that exists in a zone with an address record and no AAAA is
answered **NOERROR with an empty answer section** and the zone's SOA
in the authority section. NXDOMAIN would say the name does not exist,
which makes a client give up on every type at once. The reference
implementation agrees, measured against the bytes: a forty-three octet
reply, flags word `0x8180`, counts `0/0/1` whose one additional is the
query's own EDNS OPT, and nothing forwarded
(`dns-aaaa-for-a-only-is-nodata`). A zone's apex is answered the same
way for a type it does not carry, because the apex exists whatever
else the zone holds -- it holds the SOA and the NS.

A name *inside* a zone that nothing holds is an **authoritative
NXDOMAIN** with the zone's SOA, and it is never forwarded. There is
nowhere else the answer could come from, and asking anyway would tell
an upstream resolver which of the network's names are unused.

**Teneral's denials are authoritative, and the reference's are not
always, so the difference should not be read later as a bug.** The
reference distinguishes a domain it merely serves locally from a zone
it has been declared authoritative for. In the first, a miss is an
unauthoritative, uncacheable NXDOMAIN with an empty authority section
and the `aa` bit clear (`dns-local-miss-is-unauthoritative-nxdomain`),
and the apex has no SOA at all
(`dns-local-domain-has-no-apex-soa`); in the second, both a miss and a
wrong type carry `aa` and the zone's SOA
(`dns-authoritative-zone-miss-carries-the-soa`). Teneral follows the
authoritative shape, and that is a choice rather than a copy: a
teneral zone is a resource an operator created and this daemon is the
only source of that network's names, so there is no configuration in
which it is merely forwarding with exceptions. Answering without `aa`,
or without the SOA that tells a resolver how long the denial is good
for, would be disclaiming an authority it actually has.

## The hygiene rules

Three behaviours the reference implementation has switches for. Two
are rules here rather than switches, and the third needs no code.

**A single-label name is never forwarded.** A name with no dot in it
is a name a client's own resolver has not qualified -- somebody typing
a host name into a browser, or a program reading one out of a
configuration file. There is no authority for it anywhere, so
forwarding it sends whatever the user typed to the upstream resolver,
which is both a leak and a query that cannot succeed. It is answered
NXDOMAIN, with the `aa` bit clear because this daemon is not the
authority for the root. The reference forwards such a name by default
and has a switch that stops it
(`dns-single-label-forwarded-unless-refused`), with the client told
NXDOMAIN either way -- so the difference is invisible to the client and
visible only on the wire going out. The root itself is deliberately not
covered: a query for `.` has no labels rather than one, and is a
legitimate recursive question about the root zone.

**A reverse query for private, shared or link-local space this
interface does not serve is never forwarded.** It can only be answered
by whoever runs the network it is on, so asking an upstream cannot
produce an answer worth having and does tell that resolver about
addressing it has no business knowing. It is answered NXDOMAIN. The
set is the three private ranges of RFC 1918, the shared address space
of RFC 6598 and the link-local range of RFC 3927 -- what the
reference's own suppression was measured covering, plus the two later
ranges that have the same property. Loopback and multicast are
deliberately absent: nothing on a served link is numbered out of
either, and a rule that covered everything would be a rule nobody
could check against a measurement.

The two rules are registered differently and on purpose. The
single-label guard sits in front of the forwarder, so it exists only
where a network forwards; the private reverse zones are registered
whether a network forwards or not, so that answer does not depend on
whether an upstream happens to be configured.

**Serving a domain locally and never asking anybody else about it
needs no code.** A name inside a zone this network publishes that
nothing holds is already an authoritative denial rather than a
forward, because the zone's handler is what the label walk reaches. So
the reference's switch for that behaviour is what a per-network zone
*is* here, and implementing it a second time would be writing the same
rule in a second place for it to disagree with the first. It is
asserted in the tests anyway.

## Running it

The daemon serves DNS only for interfaces it is told to. With no
`--dns-interface` it is exactly the daemon it was before: no socket is
bound and no port is held.

| Capability | For |
|------------|-----|
| `CAP_NET_BIND_SERVICE` | Port 53, UDP and TCP, on a host whose unprivileged port range starts above it. |

That one and no others, which is **one less than the DHCPv4 front-end
needs**: there is no socket below the IP layer here, because a query
arrives from a client that already has an address, so there is no
`CAP_NET_RAW`. `CAP_SYS_ADMIN` is needed as well where any interface
is named with a namespace, which is what `setns` needs and the only
thing it is needed for, and it is broad and effectively root-equivalent,
unlike `CAP_NET_BIND_SERVICE`; see [the namespace
datapath](namespaces.md#what-privilege-this-needs). Teneral was run in
the lab serving two overlapping networks from one process, as an
unprivileged uid holding `cap_net_bind_service` and nothing else.

By hand, with the interface already configured with exactly one IPv4
address:

```
# Grant the binary the one capability, once. Add cap_sys_admin to
# serve an interface inside a namespace.
sudo setcap cap_net_bind_service+ep /path/to/teneral

teneral serve --store /var/lib/teneral/store.sqlite \
    --dns-interface br0
```

and, against the running daemon:

```
teneral create-network lab
teneral attach-interface lab root br0
teneral create-zone lab lan 600
teneral create-static-record lab printer.lan a 10.0.0.31
teneral create-upstream-resolver lab 10.0.4.1
```

The interface must be attached before the daemon will serve it: a
named interface no network has claimed is a refusal to start, naming
it, because a daemon that bound port 53 and then answered nothing on
it would leave every client on that link resolving nothing against a
server that was listening. An interface named twice, an interface with
no single address to derive a prefix from, and a zone no answer can be
built from are refused at the same point and before any socket is
opened. Packaging and how the capability is granted in a deployment
are not decided here.

`--dns-port` defaults to 53 for UDP and TCP alike, and is a flag so
that a test can use a port the kernel chose. A client cannot be told
to use another port, so a deployment has no reason to move it.

**Both a UDP socket and a TCP listener are bound per served
interface**, each to that interface's own address rather than to the
wildcard -- a wildcard socket would answer a query that arrived on any
interface out of this interface's catalog. TCP is here because a
resolver without it fails on an answer that does not fit a datagram,
and that failure happens in the field rather than in a test. It is the
only listening TCP socket this daemon has: a connection may sit idle
for five seconds and may have a handful of replies queued on it, which
is what stops a peer that connects and says nothing, or that stops
reading, from costing a task and a buffer indefinitely.

At startup the daemon logs one line per served interface, naming the
network that claimed it, the namespace, the address and prefix derived
from it, the zone suffixes it publishes, how many upstream resolvers it
forwards to, the names it forwards out of its own zones, whether client
names are accepted, and the port. That line
is the whole of where an answer comes from, made visible, and it is the
first thing to read when a query was answered with something nobody
expected. Everything in it is read when it is logged rather than
remembered.

Note that a zone, a resolver or a forwarded name added while the daemon
runs needs a restart to be served, where a record inside an existing zone does not;
[one catalog per network](#one-catalog-per-network-and-the-socket-is-what-picks-it)
says why.

### When a server stops by itself

Each served interface is two servers, one for its UDP socket and one
for its TCP listener, each awaited by a task of its own. The library
reports a dead socket only to whoever awaits the server, and a server's
wait ends only when every socket it owns has ended, so one server
holding both would leave a dead UDP socket unnoticed while the listener
lived. A server that ends when nobody asked it to stop is a failure and
stops that network, with a message naming the transport, the
interface, the namespace and the network, as a dead DHCPv4 socket
does: a daemon that keeps handing out leases naming itself as the
resolver while no resolver is running is worse than one that stopped.
What stops is the network and not the process, because one process
serves many of them: that network's sockets are closed -- both
transports, and its DHCPv4 socket with them -- and every other network
goes on being answered. When the last served network has gone the
daemon stops, and exits non-zero, that being the point at which the
same sentence is true of the whole process. An ordinary `SIGTERM` is
unchanged and silent about sockets.

**The failure is noticed at the next read of the socket, not when it
dies.** A socket destroyed from outside the process keeps its address
and loses its interface binding, and reports nothing by itself; the
error reaches the server on its next read. In the lab, with both UDP
sockets destroyed by `ss -K`, the daemon was still running sixty
seconds later with nothing sent to it and stopped one second after the
next query. On a network where clients ask constantly that is prompt;
on an idle one the window is bounded by whatever next asks a question.
Closing it would mean polling a socket nobody is using, a cost on every
served interface for a failure nothing yet notices, so it is not done,
and a reader of the log should date the failure to the destroy and not
to the line.

### What a running daemon reports

Four counters on the `diagnostics` operation
([control-api.md](control-api.md)): queries answered authoritatively,
queries forwarded, queries refused, and answers given authoritatively
for a name outside the serving network's own name space. The first
three partition every answer, so they add up to the queries that
reached a socket. A forwarded name's answer counts as forwarded, and
an answer to a query of one label as answered locally. The fourth
should always be zero, and one non-zero
reading is a defect in teneral rather than a misconfiguration.

That last counter is weaker than the DHCPv4 counter it is named after,
and the difference is worth knowing before it is read: the store
refuses a row from another network before it is used, so that counter
counts refusals, where here the DNS library has already written the
reply by the time the daemon reads what it said. This one counts a
*detection*. The prevention is the structure -- a catalog per network,
reached by the socket -- and the counter is the belt-and-braces reading
that should never move.

## The limits

Each of these is a narrowing kept on purpose, and each says what it
costs.

| Not done | Why, and what it costs |
|----------|------------------------|
| **DNSSEC, in either direction** | A validating forwarder is a different product and an authoritative signer needs key management this project has no answer for. It is *absent from the dependency tree* rather than switched off: no feature that would compile it is enabled, so there is no validator here to be wrong. Costs a deployment that wants validated answers an upstream resolver that does one. |
| **AAAA and `ip6.arpa`** | IPv6 is out of this project, and the follow-on is its own plan. Note this is not the same as ignoring the type: an AAAA query for a name a zone holds is answered NODATA and not NXDOMAIN, which is the whole of [that section](#nodata-against-nxdomain). |
| **Zone transfer, in either direction** | REFUSED rather than NOTIMP, because the server does implement the question and has been configured not to answer it, which is what a policy refusal is. There is no secondary and no notify, so a serial has no consumer. A transfer that worked would hand one network's whole name space to whoever asked. The reference refuses one too (`dns-zone-transfer-refused`). |
| **DNS over TLS, DNS over HTTPS, QUIC, and any listener but port 53** | Each brings a TLS stack and its crypto provider into a tree that has none, for a transport no consumer has asked for. The absence is the supply-chain argument, and `cargo tree --workspace -e normal` is what proves it. |
| **Any record type but an address record, an alias and a text record** | SRV and MX are not served, nor is anything else. A record of a type nothing answers would be a configured answer that is silently never given, so a type arrives in the same commit as its answer: the store's constraint, its record type and this front-end's answer. The first consumer to ask for SRV or MX is what should drive it. AAAA is missing for a different reason and has its own row. A record name may hold an underscore in any label, so the `_tcp` of an SRV name can be written; it is the type that is missing. A host name -- a binding's, a client's -- and a zone's suffix may not, because RFC 1123 section 2.1 restricts a host name entire, and a suffix that held one would make every host name the zone publishes one that cannot be a host name. |
| **An upstream resolver with a port or a preference** | A resolver is keyed by network and address, so a network cannot forward to two resolvers at one address on different ports and cannot say which to prefer. Port 53 is what a deployment uses and no consumer has asked for another. It costs the tests something today: a stub upstream has to bind a distinct loopback address on port 53 rather than an ephemeral port. |
| **An Extended DNS Error on a refusal** | The reference's REFUSED carries an EDNS Extended DNS Error of 14, "Not Ready", which tells a client *why* it was refused. Teneral sends the bare REFUSED, and the reason is the library rather than the choice: its EDNS option type has no variant for an extended error, and the response's EDNS record is assembled inside its own request handling where a zone handler cannot reach. A refusal is therefore not diagnosable from the wire. |
| **The recursion-available bit on an authoritative answer** | RFC 1035 section 4.1.1 defines `ra` as denoting whether recursive query support is available *in the name server*, which is a property of the server and not of the answer. Teneral sets it only on an answer its forwarder produced, so a network that really will recurse still clears the bit on every answer out of its own zone, which is untrue -- and a stub resolver entitled to believe it could stop asking teneral for any name outside the zone. **This is a defect and not a choice.** It is blocked on the same thing the Extended DNS Error is: the library builds the response header inside its own request handling, and a zone handler returns a lookup result and never sees it. One piece of work would close both. The differential corpus keeps `ra` in its divergent list, so the day it becomes settable a case fails and says so. |
| **A reverse answer for the apex NS host** | `ns.<suffix>` is answered forward, from the arrival interface's address, and has no PTR of its own: the reverse side reads rows and this name is not one. A network publishing two zones derives two of these hosts for one address with nothing to choose between them, so the alternative is a reverse answer naming a host nobody configured. Costs a resolver that validates a delegation by reverse lookup the confirmation it was after; the forward answer, which is what following an NS record needs, is there. |
| **A network namespace** | A served interface may be in a network namespace of its own, named to `--dns-interface` as `<namespace>/<ifname>`; one named bare is attached under `root`, which is the namespace that is not entered. The sockets are created by this daemon's own code and handed to the server already bound, which is the seam a namespace needs -- entering one is a per-thread operation around a bare `bind` -- but it is not the whole of what a namespace costs. `setns` moves a thread, and a question answered in the asking thread's namespace rather than through a socket has to be asked of a thread that is in the right one: the address and prefix an answer is derived from is such a question, because `getifaddrs` opens a netlink socket of its own for each call. The socket a *forwarded* query leaves by is the third such question and was the costliest to get wrong, for the reason [forwarding](#what-is-answered-and-what-is-forwarded) gives. So the variation is a thread per namespace that creates every socket and goes on answering, not a change to where `bind` is called. The whole of it is [the namespace datapath](namespaces.md). |

## Where this was measured

The behaviours above that no RFC specifies were measured against
dnsmasq in the Linux-bridge lab; [provenance.md](provenance.md) has the
rows, and [differential-rig.md](differential-rig.md) describes how a
captured exchange becomes a case that compares teneral's reply with
the reference's field by field, including how a divergence this
front-end ships on purpose is asserted rather than deleted.

Expect one length difference that is not a defect. The DNS library
writes an answer's owner name out in full where dnsmasq writes a
two-octet pointer back to the question's copy of it, so the same reply
is longer here. Message compression is optional in RFC 1035 section
4.1.4 and a conforming receiver has to accept either form, so a case
either declares the length divergent or compares it only where both
implementations encode the same way.

The DNS library's subtree adds thirteen compiled crates for the
forwarder on top of what was already in the tree for the DHCPv4
front-end's domain-name options, and `make deny` passes with no
exceptions. `ring` and `untrusted` appear in `Cargo.lock` and in no
build: a weak feature reference records a lockfile entry for an
optional dependency nothing enables. The master plan's *Future work*
says what that costs one day.
