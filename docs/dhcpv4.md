# The DHCPv4 front-end

What `teneral-dhcp` does, what it refuses to do and what each
refusal costs, and how to run it. It is written for somebody who has
not read the plan that built it. The behaviour is cited to an RFC
section or a measured row in [provenance.md](provenance.md); where
this page names a row, that row is the evidence and this page is only
the summary.

The front-end serves DHCPv4 on named interfaces of one host, each in
its own network namespace or in none, answering each client from the
network that claimed the interface the request arrived on. It reads
the binding store and writes leases into it. It holds no per-network
state of its own, so there is nothing to configure on it except which
interfaces to serve. What a network's answers say beyond what its
interface tells them -- a router or a resolver that is not this
machine, and five other options -- is a value in the store, covered in
[configuring an option value](#configuring-an-option-value).

It does not serve BOOTP-only clients, relayed requests, DHCPv6, PXE
or boot options, or any option outside the seven an operator can
configure and the derived ones. Each is covered below with the
reason.

## The three layers

`teneral-dhcp` is a library crate beside the store and the control
API, not a module of the `teneral` binary. A binary has no lib target,
so nothing in its integration tests could call it, and the
differential rig has to call whatever builds a reply. It depends on
`teneral-store` for the trait and not on `teneral-api`: a front-end is
a consumer of the store, and a dependency from the front-end onto the
control plane would make the layer diagram in
[ARCHITECTURE.md](https://github.com/shakenfist/teneral/blob/develop/ARCHITECTURE.md)
untrue.

Inside the crate there are three layers, and the seams are chosen so
that the part the repository's tests cannot reach is as small as it
can be made.

| Layer | What it does | What it may not do |
|-------|--------------|--------------------|
| `wire` | Bytes to a parsed request, and answer parameters to bytes. Every malformed-packet test and every option-encoding test lives here. | Read the store, open a socket or ask the time. |
| `decide` | A parsed request plus the interface it arrived on, asked of the store, producing an answer or a silence. It resolves the network, builds the client's identity, and writes leases. Every two-network test lives here. | Open a socket. It sends through a one-method trait, so it is tested against a recorder. |
| `datapath` | The sockets: receiving with the kernel's report of the arrival interface, naming the egress in each message, and the frame that reaches a client with no address. | Decide what a client is told. It decides where the bytes go. |

The reason for the shape is that `make test` cannot open an
`AF_PACKET` socket and has one interface, loopback. Anything decided
inside the datapath is decided where the repository's tests cannot
see it, so every judgement is pushed above that line, and what is left
untested is "the bytes went out of the right descriptor", which the
lab measures with a real client. See [development.md](development.md).

Decoding uses the `dhcproto` crate, behind guards that run first.
Encoding does not: that crate holds options in a map keyed by code and
so emits them in code order, while the order an answer's options are
written in is a measured property of its bytes, so the encoder is this
project's own.

## Which messages are answered

| Message | Answer |
|---------|--------|
| DISCOVER | An OFFER, and a lease written for the network's full lease time. The address is the one a binding reserves for this client if there is one, otherwise the store's choice, honouring an address the client asked for only at its place in RFC 2131 section 4.3.1's order. |
| REQUEST, naming this server | An ACK if the address is one this network may give this client, otherwise a NAK. |
| REQUEST, naming another server | Nothing. It is not this server's to answer. |
| REQUEST, naming no server, with `ciaddr` set (renewing or rebinding) | An ACK from a renewal; a NAK when the store refuses because the lease lapsed or another client holds the address. |
| REQUEST, naming no server, with the address in option 50 (checking after a reboot) | The same, except that a client this network has no record of at all gets silence, and a client naming the address its own reservation holds is given it. |
| RELEASE | The lease is revoked. No reply: the protocol specifies none. |
| DECLINE | The lease is revoked and the event is logged. No reply. |
| INFORM | An ACK carrying the derived configuration, with no address, no lease time and no lease written. |

A few of those want explaining.

**Silence to a client with no record.** RFC 2131 section 4.3.2 makes
it a MUST that a server with no record of a client stays silent to its
post-reboot request, and gives the reason: two servers that do not
talk to each other have to coexist on one wire. Two DHCP servers on a
bridge is what a migration looks like, and a teneral that NAKed every
other server's clients when they rebooted would break the network it
was added to. A *record* is a lease the client holds in this network,
live or lapsed, or a binding configured for it here. Where there is
one and it disagrees with the client, the answer is a NAK. A lease
held in another network is not a record in this one. The row is
`dhcp-init-reboot-silence-without-a-record`.

**An OFFER commits a lease.** The lease row is written before the
OFFER is sent, for the network's whole lease time, and it is visible
to `list-leases` and to a watching consumer immediately -- before the
client has accepted anything, and whether or not it ever does. That is
worth knowing in two places. An operator looking at a pool that seems
fuller than the number of working clients is probably looking at
offers nobody took up, and each of those holds its address until the
lease lapses. And a consumer counting leases is counting clients that
have been offered an address rather than clients using one.

**May this client have that address.** `allocate_lease` chooses an
address and `acquire_lease` records one somebody else chose, and
neither answers "may this client have the address it just asked for".
`acquire_lease` is deliberately permissive, because an operator
configuring a reservation may name an address outside every range. A
client on the wire must not be able to talk its way into one, so the
front-end checks the named address against the network's ranges and
against what its other bindings reserve before it acquires. That is
the one place this layer reads facts out of the store to answer a
question; it does not choose an address, which stays the store's job.

**DECLINE is the cheap answer.** A DECLINE says the address teneral
handed out is already in use by something the store does not know
about. The complete response is to stop offering that address, which
needs a state the store does not have: an exclusion that allocation
consults and that expires on its own. What teneral does is revoke the
lease and log the event, so the address returns to the pool and may be
offered again. If the conflict is permanent that is a loop, with the
client declining and being offered the same address until something
else changes. What it does not do is stay silent, because a DECLINE is
the clearest evidence a server ever gets that its belief is wrong.

**A relayed request is dropped.** A non-zero `giaddr` is not
answered. Answering a relay correctly means replying to the relay and
taking the subnet from `giaddr` rather than from the arrival interface,
which needs a subnet model teneral does not have: everything below is
derived from the interface. Answering one incorrectly means a lease in
the wrong subnet. The drop is logged once per relay and interface
rather than once per packet, so a misconfigured relay costs one line
and is not mistaken for a silence nobody chose. The record of which
relays have been reported is bounded, because its key comes from a
packet, and at its limit it forgets the oldest, which may cost a
second line about a relay last seen long ago.

**An unclaimed interface is a refusal.** A request arriving on an
interface no network has claimed is not answered, and the daemon logs
the interface by name. At startup the same condition refuses to start;
see below.

## The options in an answer

An answer to a client that asked for nothing carries nine options in
this order, which is what the reference implementation was measured
sending (`dhcp-unasked-option-set`), and a tenth where the client's
network publishes exactly one zone. Each comes from the only honest
source, and none from configuration the front-end keeps. The table
below has a row per option this front-end can send rather than per
option it does: nine of them is the shape of an answer from a network
with nothing configured. Two of the rows are conditional: a value an
operator configured for that code replaces the derived one, in the
same position.

| Option | Source |
|--------|--------|
| 53 message type | The answer being built. |
| 54 server identifier | The address of the interface the request arrived on. |
| 51 lease time | The network's lease time. |
| 58 renewal time (T1) | Half the lease time. |
| 59 rebinding time (T2) | Seven-eighths of the lease time. |
| 1 subnet mask | The prefix configured on that interface. |
| 28 broadcast address | That address and mask. |
| 3 router | The network's configured router, where it has one; otherwise the interface's own address. |
| 6 name server | The network's configured name servers, where it has them; otherwise the interface's own address. |
| 15 domain name | The suffix of the one zone the network publishes, where it publishes exactly one. |
| 4 time server | The network's configured value, where it has one; otherwise not sent. |
| 42 NTP servers | The network's configured value, where it has one; otherwise not sent. |
| 44 NetBIOS name servers | The network's configured value, where it has one; otherwise not sent. |
| 119 domain search list | The network's configured value, where it has one; otherwise not sent. |
| 121 classless static routes | The network's configured value, where it has one; otherwise not sent. |

Option 15 comes tenth, immediately after option 6, which is where the
reference implementation was measured putting it
(`dns-domain-name-option-position`). See [the domain
name](#the-domain-name) for when it is sent and when it is not.

**The order of the five configured codes is teneral's own choice and
not a measurement.** They are written after option 15, lowest code
first -- 4, 42, 44, 119, 121 -- and before the client's name. The
reference implementation emits a configured option in the reverse of
the order it appeared on its own command line, so its order is a fact
about how somebody wrote a configuration file and not about the code
(`dhcp-configured-option-order`). Teneral reads its values from a table
keyed by network and code, which has no such order to reverse, and the
key's own order is the one that needs no second rule to state. RFC 2131
specifies no order and a client reads an options area by code. Where
only one is configured the two implementations agree, each putting it
eleventh. Where several are, they differ, and the differential rig
declares that as a divergence while comparing every option's own
octets.

The same reference measurement is why option 15's position here is
only the position with nothing configured: with a router and a
resolver configured the reference moves option 15 from tenth to
eighth and puts the two configured values after it
(`dhcp-configured-router-and-resolver-position`). Teneral keeps a
configured router and resolver where the derived ones sit and option
15 where it was measured with nothing configured, so that answer is
one more place the order differs and every option's octets still
compare.

An acknowledgement carries a further option where the client asked to
be called something and the name was its to have: option 12, its own
name back, last of the lot -- eleventh in an answer that also carries a
domain, which is where the same row measured it. See [the name a
client asks to be called](#the-name-a-client-asks-to-be-called).

Router and name server default to the server's own address because
that is what the reference implementation does when nothing else is
configured, and in Shaken Fist's topology the gateway is the server, so
the derived answer is the right one and configuring it per network
would be a row for every network saying what the interface already
says.

The two times are fractions of the lease time measured on a first
grant. A renewal acknowledgement from the reference implementation was
measured carrying T1 and T2 *below* those fractions, and lower again on
each renewal (`dhcp-renewal-lowers-t1-and-t2`); the mechanism was not
established, and teneral does not reproduce it.

An INFORM is answered with six: 53, 54, 1, 28, 3 and 6, with no lease
time and no times (`dhcp-inform-answered-without-a-lease`) -- and option
15 after the sixth where there is one to send
(`dhcp-inform-answered-with-the-derived-configuration`). RFC 2131
section 4.3.5 has a server answer an INFORM with the client's
configuration parameters and does not enumerate which, so the set is the
server's to choose; the six are what the reference implementation was
measured sending with no domain configured, and the seventh is teneral's
own and claims nothing about the reference, which was never measured
answering an INFORM with a domain set. The argument for it is that an
INFORM asks for exactly the configuration an answer derives, and the
suffix is derived the same way as the mask and the router it already
carries, so telling a client that asked for its configuration everything
except its domain would be answering one client differently from another
for no reason either could see. The configured options are carried by an
INFORM's answer too, the same argument applying: a client that asked for
its configuration is asking for the routers and resolvers an operator
wrote down. A NAK carries the message type and the server identifier and
nothing else, because a refusal that carried a mask and a router would
be describing a network the client is being told it is not on.

Reading an interface's address and prefix is observation, not
per-network state: it is read again for every request and nothing is
remembered, so a front-end that holds no state of its own still holds.
An interface with no IPv4 address, or with more than one, is a refusal
rather than a guess. A server that picked one of two addresses to call
itself would answer differently depending on the order the kernel
returned them, and answering inconsistently is worse than not
answering. The refusal is logged naming the interface, because it is a
configuration fault with an operator-shaped fix.

**Replies are padded to 300 octets.** RFC 1542 section 2.1 lists
consistency checks a BOOTP entity SHOULD perform on arrival, the first
being that the IP and UDP lengths be large enough to hold the minimal
300-octet BOOTP header, and says a message failing one MUST be
silently discarded. An unpadded OFFER is under 300 octets, so teneral
without padding was sending datagrams a conforming client or relay
agent is told to drop. The padding is zero octets after the end option,
which is the pad option's own code, and it is a floor and not a limit:
the same section requires a receiver to accept a longer message. The
rows are `dhcp-reply-meets-the-bootp-length-check`, which is the RFC
requirement, and `dhcp-reply-padded-to-bootp-minimum`, which is what
the reference implementation was seen to do. They are different claims
and are kept separate.

### The domain name

A client told it is called `laptop` and nothing else cannot form a
name anybody can look up. Once a network publishes a zone there is a
source for the suffix that goes with the label which nobody invented,
so an answer carries it as option 15.

**Exactly one zone, or no option at all.** A network publishing one
zone sends that zone's suffix. A network publishing none sends no
option 15, because there is no suffix to send. A network publishing
*several* also sends none, and that is a refusal to choose rather than
an omission: one suffix is all the option can carry, so a server that
picked one of two would answer differently depending on the order the
rows came back in -- which is the same ruling an interface holding two
addresses gets, and for the same reason. Answering inconsistently is
worse than not answering.

This is deliberately not what [the DNS front-end](dns.md) does with
several zones. There a label is published under every zone the network
has, because every one of them can be answered; here only one suffix
can be sent. The two rules differ because the questions do.

**Which it is, is logged once per network at startup**, on the line
naming the served interface, rather than once per packet: a line per
answer about a configuration that is not changing would bury the ones
that are faults. The zones themselves are read per request like
everything else an answer carries, so a zone created or removed while
the daemon runs changes the next answer and not the next restart.

A zone's suffix reaches the wire exactly as the store holds it, which
is lower case and without a trailing dot. The grammar of a suffix is
the store's rule; what this front-end refuses is only a suffix longer
than the option's own length octet can describe, and the refusal costs
the client the option rather than the answer -- the same ruling an
undecodable option value gets
(`dhcp-undecodable-option-value-still-answered`). The store will not
accept a suffix that long in any case.

A refusal carries no option 15, as it carries no mask and no router: a
NAK that described a domain would be describing a network the client
is being told it is not on.

### Configuring an option value

An option value is a row keyed by network and code. The store holds
the canonical rendering as text and parses it according to its code
when it is written, so the grammar is written once and a value that
could not be encoded is refused where an operator is standing to be
told, naming the code and what was wrong with the value.

Seven codes can be configured, and no others. Options 1, 28, 51, 53,
54, 58 and 59 cannot: a mask, a broadcast address, the lease timers and
the server identifier are facts about the interface and the lease, so a
configured value could only contradict them, and a server that lets an
operator state a mask that disagrees with the one the kernel holds has
built a way to be silently wrong. Options 249 (the Microsoft form of
option 121) and 150 (a TFTP server address) are also not served: both
are defined and nothing the first consumer runs sets either, and a code
nothing serves would be a configured answer that is silently never
given.

| Option | Name | A value looks like |
|--------|-------------------------|--------------------|
| 3 | `router` | Addresses, comma separated: `192.168.1.3` |
| 4 | `time-server` | Addresses, comma separated |
| 6 | `domain-name-server` | Addresses, comma separated: `192.168.1.8,192.168.1.9` |
| 42 | `ntp-server` | Addresses, comma separated |
| 44 | `netbios-name-server` | Addresses, comma separated |
| 119 | `domain-search` | Names, comma separated: `home.stillhq.com,stillhq.com` |
| 121 | `classless-static-route` | Routes separated by semicolons, each `<prefix length>,<destination>,<router>`: `0,0.0.0.0,192.168.1.3` |

A list keeps the order it was written in. These lists are in order of
preference, so sorting one would quietly make an operator's second
resolver their first. Space around an entry is removed, and an empty
entry or an empty value is refused rather than repaired.

Option 119 is compressed as RFC 3397 section 2 describes, with pointer
offsets counted from the start of the option's value. A household's two
search names occupy twenty octets rather than thirty-one, and the bytes
match the reference implementation's on every shape it was measured in
(`dhcp-domain-search-is-compressed`). Option 121 carries only the
significant octets of each destination, so a default route is five
octets: one of prefix length, none of destination and four of router
(`dhcp-classless-route-destination-is-significant-octets`). A
destination with bits set below its prefix is refused, because those
bits have nowhere to go on the wire and the route a client installed
would not be the route the operator wrote.

The operations are `create-dhcp-option`, `update-dhcp-option`,
`delete-dhcp-option`, `get dhcp-option` and `list dhcp-options`; see
[control-api.md](control-api.md). Creating one is a compare-and-set
against the code not being configured, and updating or deleting is one
against the position it was read at. A value is read for every reply,
so a change applies to the next answer and not the next restart.

**Two refusals.** A value that cannot be encoded is refused on the write
path: an address that is not one, a name that breaks the host-name
rules, a prefix longer than 32, a destination with host bits set, or an
entry that is empty. And a value that would occupy more than 255 octets
is refused, naming the length. That is the most one option's length
octet can describe; RFC 3396 describes how to carry more by splitting it
across several instances of the code, and teneral does not. Splitting
needs a second encoding and a length computation inside the function
that writes the bytes a hostile client's packet reaches, which is
infallible on purpose, so the failure is kept where an operator is
standing. The reference implementation was measured refusing the same
configuration at the same limit and declining to start, and never
splitting (`dhcp-overlong-option-refused-at-configuration`). The length
checked is the value written out in full: compression only shortens, so
that is an upper bound on whatever the encoder writes, and it can refuse
a value a compressing encoder would have fitted but can never accept one
that would not fit. The household's search list saves eleven octets by
compression against two hundred and twenty-four of headroom, so no real
configuration meets the difference.

**What nothing bounds is the sum.** The refusal is per code. Seven
codes at that limit, with a suffix and a client's name beside them,
make a DHCP message of 2,386 octets where RFC 2131 section 2 obliges a
client to be prepared for 548 of them. Teneral does not read option 57,
the maximum message size a client may state, and RFC 2131 puts no
requirement on a server to honour it in any case; the reference
implementation accepts a value too large for the reply, drops it and
says so only in its own log
(`dhcp-option-without-room-is-dropped-silently`), and which option it
drops was not measured. So an answer is sent whole, and a configuration
that large is a larger reply than a client must accept. The
configuration this was built for is 59 octets of options in a reply of
412, and a test asserts both numbers and that the worst case exceeds
the bound, so that bounding it without saying so fails. The fix needs a
budget that knows what the client said it can take and a rule for what
is dropped first, and a bound on the write path cannot be made
honestly because the store does not know the suffix, the client's name
or option 57.

**A value this layer cannot write costs the option and not the
answer, and is logged.** A row the store accepted is always writable,
so this is a report of a value that reached the column some other way:
the reply goes out without the option and a line carries the code and
what about the value could not be carried.

### What is deferred

A boot server, an MTU, and any option outside the seven are not
available. Each is a code with a value and would be a row in the same
table, with its encoder written in the same change.

## The lease time

The lease time is a column on the network, `lease_seconds`, with a
schema default of 43200 seconds (twelve hours, which is the lab's
`dhcp-range=...,12h`). It is set with `update-network`:

```
teneral update-network lab 3600 --expected EPOCH:SEQUENCE
```

The position is the `cursor` of a `get` of the network, and the write is refused if
the network has moved since. The operation sets the whole of what a
network configures, so that invocation also turns
`--accept-client-names` off; a caller changing the lease time alone
passes the flag back as it found it. The value must be positive and no more
than 4294967295, since a longer lease is one an operator could set and
never see take effect. There is no `--lease-time` flag: a daemon-wide
flag for a per-network value would be configuration outside the API.
It is on the network rather than the address range because teneral's
range is not dnsmasq's. A binding's address need not lie inside any
range, so a lease time on the range leaves the question of what lease
time such an address gets with no answer, and the usual patch for that
is a network-level default, which is the thing the column is. A
per-range override waits for a consumer that wants two lease times in
one network. [binding-store.md](binding-store.md) describes the column.

The shortest lease is two seconds. Below that the renewal and
rebinding times derived from it come out as zero, which tells a client
to renew immediately and gives it no interval in which to do it.

**The lease time is also the blast radius of a flood.** Because a
DISCOVER commits a lease for the full term, any host on the link can
vary its `chaddr` and consume one pool address per packet, each held
until it lapses -- so a twelve-hour lease over a pool of fifty
addresses is fifty packets away from a pool that answers nobody for
twelve hours. Nothing in DHCP authenticates a client, so the exposure
is inherent rather than a defect, but the lease time is the dial that
sets how long it lasts and the pool size sets how little it takes. On
an untrusted link, prefer a short lease and a pool larger than the
number of clients. A shorter offer term that the REQUEST extends would
narrow it further; teneral does not do that, because what the
reference implementation does with an offer no client accepts has not
been measured here.

## The name a client asks to be called

A DHCPv4 client may send option 12, the name it would like to be known
by. What teneral does with it is governed by one column on the network,
`accept_client_names`, which is **off unless an operator turns it on**:

```
teneral update-network lab 43200 --accept-client-names --expected EPOCH:SEQUENCE
```

The switch is per network and not a flag on the daemon, and the default
is the whole of the safety argument rather than caution. The name
arrives in an unauthenticated packet, so a network that accepts one has
accepted a write into its own name space from whoever is on the link.
Two deployments want opposite answers: a home network wants a client's
own name, because nobody is going to configure a reservation for a
phone, while a deployment that writes the name it wants into a binding
should never let a guest choose one. One process serves both, so the
answer is a value on the network. It is the equivalent of the reference
implementation's `--dhcp-ignore-names`, inverted: there the names are
taken unless the flag says otherwise.

The option sets the whole of what a network configures, so a caller
changing the lease time alone passes the switch back as it found it.
`update-network` without `--accept-client-names` turns it off.

**Where the switch is off** a client is answered exactly as a client
that asked for nothing is: it gets its address, its lease carries no
name, and nothing is logged. A line per packet about a switch that is
off would bury the faults in a deployment that configures every name
itself.

**Where it is on** the name is validated, stored on the lease, and
echoed back in the acknowledgement if it was the client's to have.

### One label, and no dot

A client's name is **one label**: letters, digits and hyphens, no
leading or trailing hyphen, at most 63 octets, and no dot at all. The
character rules are the ones every name in the store is held to
([binding-store.md](binding-store.md)); the label rule is this one's
own, and the dot is the refusal that matters. A zone's suffix is
appended by whatever publishes the name, so a client that cannot send a
dot cannot place itself inside another network's zone, deeper in its
own, or at a zone's apex.

A name that fails is **refused as a name while the lease is still
granted**, and the refusal is logged with the value the client sent.
That is the same ruling the reference implementation was measured
making about an option whose value will not decode
(`dhcp-undecodable-option-value-still-answered`), and the one this
front-end already makes about an attribute the store would not hold as
a selector value. A name that is not text at all never reaches the rule
-- the parser drops the option and records the code, which is the
paragraph on [value failures](#what-the-parser-refuses).

### Which name a network answers with

Three things can supply one name, and they are in precedence order:

1. a static record an operator wrote into one of the network's zones;
2. a binding's hostname;
3. the name a client asked for, on the live lease that got there first.

The loser of a collision gets **no name at all** -- no `-2` suffix, no
truncation -- because a client that silently became `laptop-2` is a
worse outcome than a client with no name, and because inventing a name
is inventing a fact about a machine.

Two labels are nobody's whoever asks: `ns` and `hostmaster`, which
every zone a network publishes derives a name from. A client called
`ns` would otherwise answer under the name its zone publishes as its
own name server, which is a takeover an unauthenticated packet reaches;
the reasoning is in
[binding-store.md](binding-store.md#which-name-a-network-answers-with).
A client that asks for one is given its address and told no name, and
the note says which of the two reasons it was.

The precedence is evaluated where a name is **read** and nowhere else.
Two things follow, and both are properties an operator can rely on. A
binding configured after a lease has taken the same name takes the name
back at once, with no sweep and no restart. And a lease keeps a record
of what its client asked for even while something else holds the name,
so the name passes to it when the holder ahead of it goes away -- a
binding removed, a record deleted, an incumbent's lease lapsing.

### The echo, and the one place teneral diverges on purpose

An acknowledgement echoes option 12 **only where the name was the
client's to have**: the network accepts client names, the value is a
name, and the answer to "which name does this network answer with for
this address" is this client's own lease. An offer never carries it.

Both halves of that are measured. A client's name comes back in the
ACK and not in the OFFER
(`dhcp-ack-echoes-the-clients-host-name`), tenth, after the nine
unasked-for options, and the differential corpus compares teneral's
bytes against dnsmasq's for exactly that
(`dhcpv4-request-ack-dhclient`, `dhcpv4-renew-ack-dhclient` and
`dhcpv4-request-ack-network-two`).

What teneral does **not** reproduce is what happens when two clients on
one link ask for the same name. The reference implementation was
measured giving the name to the *latest* claimant: the incumbent's
lease line lost its name, the forward name moved to the newcomer, a
reverse lookup of the incumbent's address became NXDOMAIN and was then
forwarded upstream, **both** clients were acknowledged with option 12
carrying the name -- so the dispossessed one was told it held a name it
had just lost -- and nothing was logged about any of it with DHCP and
query logging both on
(`dns-client-name-collision-dispossesses-the-incumbent`).

That is a name-hijack primitive on an unauthenticated protocol: any
client on the link can take any other client's name by asking for it,
and can then watch the victim's address be looked up on the public
internet. Teneral keeps the incumbent's name, tells the newcomer
nothing about a name it does not have, and logs the collision naming
the network, the value asked for and what holds it. The measurement is
the argument for the divergence rather than against it, and the
divergence is asserted in the differential rig rather than left
undocumented.

A renewal carries the name again, as a renewal does, and is answered
the same way: the name on a lease is what its client is asking to be
called *now*, so a client that stops sending one stops having one.

### What a name is not

A client's name is not a lease and not an address. Losing it costs the
client its name and never its lease, which is why every refusal above
is a line in the log beside a complete answer. And storing a name is
not the same as answering with it: the lease records what the client
asked for, and [binding-store.md](binding-store.md) is where the two
reads that decide what a network answers with are described.

## How a packet becomes a selector value

The store normalises a hardware address and nothing else, and says
that the front-end which renders an option into a selector value owns
the choice of form. The configuring side and the matching side have to
agree on it and the store cannot check that they do. Get it wrong and
a reservation is configured, shows in every listing, and never matches
a real client. So these are the forms an operator types:

| Attribute | Form |
|-----------|------|
| Hardware address | `chaddr` truncated to the `hlen` octets the client declared, as lower-case colon-separated hex. The store accepts three written forms, so an operator may type any of them. |
| Client identifier (option 61) | Every byte of the option, including the leading type byte, as lower-case colon-separated hex. This is the form the reference implementation's lease file uses, so a value can be pasted from one. |
| User class (77), vendor class (60) | The option's bytes as text, when they are valid UTF-8 and the store will take them. |
| DUID and IAID | Never presented by a DHCPv4 client. |

An attribute the store will not take -- a vendor class with a control
character, a client identifier that is empty or over its limit, a
hardware address that is not six octets -- is not presented, and the
fact is recorded the way a dropped option is. The client loses that
attribute and keeps its lease. The test that checks the agreement
renders a value from a packet's bytes, configures a binding with the
value an operator would type, and matches the packet against it; a
test of the renderer alone would be asserting the renderer against
itself.

### A client that stops presenting its client identifier

A lease records one holder: the highest-precedence attribute the
client presented when it acquired the address. The lookup that asks
what a client holds does consult every attribute it presents, so a
client that begins presenting something of *higher* precedence is still
recognised. What cannot be fixed that way is the converse: a client
that supplied a client identifier and later stops supplying one
presents nothing that matches the attribute its lease was recorded
against. As far as anything can tell it is a different client, so it
is given a second address and the first stays held until it lapses.

This is declined rather than overlooked. Recognising the client again
would mean recording every attribute it presented at acquisition and
matching on any of them, which is a side table, a retention question,
and a deliberate decision to treat two identities as one machine --
the guess RFC 2131's own warning about keying on a hardware address is
about. The store cannot know, and one that guessed would hand a client
another client's address wherever the guess was wrong. If this shows
up in practice the fix is for the client to present the same
identifier consistently.

## The namespace `root`

An attachment is identified by a namespace and an interface name, and
the namespace is a required string. An interface in no namespace of
its own is attached under `root`:

```
teneral attach-interface lab root br0
```

The startup line names the namespace, and `--dhcp-interface` looks the
interface up under the namespace it names: `ns-gw1/br0` names one, and
a bare `br0` names `root`. What entering a real one involves, and what
it costs, is [the namespace datapath](namespaces.md), which both
front-ends share.

It is not `/`, which was the first choice and cannot work. An
attachment's identity reaches an event as its two halves joined by
`/`, so the store refuses that character in either half rather than
escaping it, to keep `a/b` plus `c` from becoming the same event as
`a` plus `b/c`. It is not an empty string, which is indistinguishable
from a field somebody forgot to fill in, and not `.`, which would be
collapsed by any consumer that put an attachment's identity in a URL
path.

`root` can collide, because `ip netns add root` succeeds. The
collision is loud: an attachment is keyed by `(namespace, ifname)`, so
an interface here and an identically named one inside a namespace
called `root` claim one identity, and the store refuses the second
claim naming the holder. Nothing leaks between networks and nothing is
answered wrongly; an operator is told they cannot attach that
interface, and can rename the namespace. That is cheaper than changing
an identity format every event already carries, and a deployment with
such a namespace and an identically named interface in both is
pathological.

## Running it

The daemon serves DHCP only for interfaces it is told to. With no
`--dhcp-interface` it is exactly the control-plane daemon: no
privileged port is bound and no raw socket is opened.

| Capability | For |
|------------|-----|
| `CAP_NET_BIND_SERVICE` | Port 67, on a host whose unprivileged port range starts above it. |
| `CAP_NET_RAW` | The `AF_PACKET` socket, which is how a reply reaches a client that has no address yet. |

Those two, and `CAP_SYS_ADMIN` as well where any interface is named
with a namespace, which is what `setns` needs and the only thing it
is needed for. `CAP_SYS_ADMIN` is broad and effectively root-equivalent,
unlike the other two; see [what privilege this
needs](namespaces.md#what-privilege-this-needs). Teneral was run in the lab serving two overlapping
networks from one process, as an unprivileged uid holding exactly the
two above; and again serving three networks across two namespaces,
holding all three. See [the namespace
datapath](namespaces.md#what-privilege-this-needs).

By hand, with the interface already configured with exactly one IPv4
address:

```
# Grant the binary the two capabilities, once. Add cap_sys_admin to
# serve an interface inside a namespace.
sudo setcap cap_net_bind_service,cap_net_raw+ep /path/to/teneral

teneral serve --store /var/lib/teneral/store.sqlite \
    --dhcp-interface br0
```

and, against the running daemon:

```
teneral create-network lab
teneral attach-interface lab root br0
teneral create-address-range lab pool 10.0.0.100 10.0.0.200
```

The interface must be attached before the daemon will serve it: a
named interface no network has claimed is a refusal to start, because
a daemon that bound port 67 and then answered nothing would be worse
than one that did not come up. An interface named twice, and an
interface with no single address to derive an answer from, are refused
at the same point and before any socket is opened. Packaging and how
the capabilities are granted in a deployment are not decided here.

At startup the daemon logs one line per served interface, naming the
network that claimed it, the namespace, the address and prefix it
derived, the lease time, the domain name its answers will carry -- or
why they will carry none -- and the port. That line is the whole of where
an answer's contents come from, made visible, and it is the first
thing to read when a client got an answer nobody expected.

A socket that can no longer be read costs the network it was serving
and not the daemon. That network's sockets are closed, with a line
naming the interface, the namespace and the network, because a daemon
that holds the protocol's port while answering nothing on it is worse
than one that stopped -- and because the port is held one interface at
a time, every other network goes on being served. When no served
network is left the daemon stops and exits non-zero, which is the
point at which the same sentence is true of the whole process and is
what a unit with `Restart=on-failure` reads.

`--dhcp-port` defaults to 67 and is a flag so that a test can use a
port the kernel chose. A client cannot be told to use another port, so
a deployment has no reason to move it, and it is not a second place to
configure one.

### How a reply reaches the client

The delivery order is RFC 2131 section 4.1's, for a zero `giaddr`
(`dhcp-reply-addressing-order`):

1. A NAK is broadcast, whatever else is true of the client.
2. Where `ciaddr` is set, the reply is unicast to it, by UDP, with the
   egress interface named in the message so that a link with no default
   route still works.
3. Where `ciaddr` is zero and the BROADCAST flag is set, the reply is
   broadcast.
4. Otherwise it is sent below the IP layer, as an Ethernet frame to the
   client's hardware address carrying the offered address.

The BROADCAST flag is read as a request for broadcast and never as
permission to unicast: a client that cleared it accepted a broadcast
reply in all seven observed transactions. Receiving uses one
wildcard-bound socket per interface, because a socket bound to the
interface's own address never sees datagrams sent to `255.255.255.255`,
and takes the arrival interface and the datagram's destination from
`IP_PKTINFO`. The interface name comes from an `ioctl` on a socket and
never from `/sys/class/net`, which shows the namespace its mount was
made in rather than the one the reading thread is in
(`netns-sysfs-ignores-setns`) -- a name read out of sysfs would answer
a request from the network that claimed an interface of that name
somewhere else entirely.

Each interface is read and answered in turn. That bounds what one
client can make the process do: the number of requests being decided
at once is the number of interfaces an operator configured, and no
client can raise it. It also keeps the datapath out of the control
plane's view bound, whose permits it cannot take. The diagnostics'
live-view count is the store's own, across the whole process, so it
includes the datapath's views and is reported beside the API's bound:
the day the two disagree is visible. They have been measured
disagreeing, through the other front-end rather than this one, and
[what the store
costs](binding-store.md#what-the-store-costs-and-when-sqlite-stops-being-the-answer)
has both numbers. The reference
implementation is single-threaded too, and the load given up is not
load this protocol produces: a client speaks twice a lease time, so
four clients on a twelve-hour lease send eight datagrams a day. If a
consumer ever needs more, the fix is a bounded worker set per socket.

## The sweeper

`--sweep-interval` is in seconds and defaults to 86400. The daemon
sweeps every network's lapsed leases on that interval and not at
startup, and logs what each sweep removed per network; a sweep that
removed nothing logs nothing.

One interval sets two things that cannot be set apart: how soon a
consumer is told an address was given up, and how long a client that
has been away keeps getting its old address back. The store picks the
second step of its selection order by finding the client's lapsed
lease row, and the sweep deletes that row. Teneral picks the lowest
free address where dnsmasq picks by client identity
(`dhcp-address-by-identity`), so the lapsed row is the only source of
address stability it has.

A day optimises for the stickiness: a client that was away for a day
gets its address back. The expiry event is a convenience, since every
read evaluates expiry against the clock and a lease on the wire
carries both `expires_at` and `expired`. Sweeping promptly would
throw away the only mechanism that gives stability in order to make a
message timelier. There is no sweep at startup so that a restart is
not itself the stickiness bound, being the event most likely to
coincide with the outage a client is returning from.

Decoupling them is possible: emit the expiry when the lease lapses and
delete the row later, which is two writes, a grace period and a row
state the schema does not have. It is written up as future work.

An interval larger than the monotonic clock can name an instant that
far ahead is refused at startup, naming the flag.

## What the parser refuses

Every refusal is a named error that the daemon logs, not a silent
drop, and none of them is an incident: each means somebody put bytes on
a link that no server should answer. The parser refuses a datagram
longer than 1500 octets before it parses anything, and one shorter
than the fixed BOOTP header and its magic cookie. The limits below are
narrowings of what the reference implementation serves, each kept on
purpose.

| The parser refuses | Why, and what it costs |
|--------------------|------------------------|
| `hlen` over 16 | The decoder sizes a slice of the 16-octet `chaddr` field by this byte. Above 16 the owned accessor panics and the borrowed one returns neighbouring packet bytes as the client's hardware address. The fix is merged upstream and in no release this project can resolve, so the guard runs before any accessor. It is a refusal and not a clamp, which would invent a hardware address. `hlen` of exactly 16 is accepted. Costs nothing a real client sends. |
| `hlen` of zero | The packet presents no hardware address. A client with none is identifiable only by its client identifier (RFC 4390 specifies that for InfiniBand), but this front-end builds an Ethernet frame for a client with no address and has nothing to address it to. Costs such a client its lease. The reference implementation also does not answer it (`dhcp-hlen-zero-unanswered`). |
| An all-zero hardware address | The same reason. An all-zero address is not one a lease can be keyed by, and would otherwise become a selector matching every such client. Costs such a client its lease. The reference implementation serves it (`dhcp-zero-chaddr-is-served`), so this is a place teneral answers less than it does. |
| A message whose `op` is not a request, or whose type is not one a client sends | An OFFER or ACK arriving on the server's port is another server or a reflection, not a question. Costs nothing: the right answer to it is silence with a name on it. |
| A plain BOOTP request, with no message type option | RFC 2131 requires the option in every DHCP message. Answering a BOOTP client as though it had sent a DISCOVER would hand a lease to a client that cannot renew it. Costs every BOOTP-only client service. The reference implementation classifies it as BOOTP and declines it where no address is configured for it (`dhcp-no-message-type-is-bootp`), but what it does where one is was not measured; teneral serves no BOOTP-only client. |
| A magic cookie that is not DHCP's | The options area is not DHCP's. A vendor-specific BOOTP message otherwise decodes without complaint and its options are read as though they were DHCP's. |
| An option record that overruns the datagram, or has a code and no length | A framing error. The boundaries of every record after it are unknown, so there is nothing to drop and carry on from, and the whole datagram goes. |
| More than four undecodable options | Each option dropped costs a decode of the whole datagram, and the number of passes is bounded only by the number of option codes the decoder has a type for, some sixty. Without a limit one packet would buy its sender sixty decodes on the one thread that serves every network. Four drops is the bound; one or two is the ordinary case of an ordinary client, and a sender offering five is not one whose lease anybody is protecting. Costs such a client its lease, and bounds the work of a packet to a constant. |

An option whose framing is sound and whose value will not decode is
**not** a refusal. It is dropped, the request records which code was
dropped, and the client is answered. The distinction between framing
and value matters because the decoder stops at the first option it
cannot read and returns *success*, so a packet with one bad option
would otherwise parse cleanly and short, silently missing whatever
followed -- possibly the requested address or the client identifier,
which are the fields that decide which address a client gets. So the
options are walked before decoding, and the two failures are treated
differently. Value failures fall on ordinary clients: a Windows machine
with a non-ASCII name sends option 12 in a local codepage, and losing
that name should cost the name and not the lease. Nothing is lost on
the options that matter, since each is asked for by name and its
absence is already a refusal. The reference implementation answers such
a request in full and omits the name
(`dhcp-undecodable-option-value-still-answered`).

A panic in the parser would be a remote denial of service against every
network the process serves, which is why every one of these is an
error value, and why `unwrap_used` is `deny` in the workspace.

## Where this was measured

The behaviours above that no RFC specifies were measured against
dnsmasq in the Linux-bridge lab; [provenance.md](provenance.md) has the
rows and [differential-rig.md](differential-rig.md) describes how a
captured exchange becomes a case that compares teneral's reply with
the reference's field by field. The datapath's reply path is proved
there, with a real client, and not by `make test`.

The decoder's dependency subtree is 54 crates counting `dhcproto`
itself, and 52 of them are in the subtree of `hickory-proto`, which
the decoder needs for its domain-name options: the DNS library, and
the URL parser and ICU Unicode tables it builds on. The only two that
are not are `dhcproto` and its macro crate. The DNS front-end wants
that library anyway, so it arrives early rather than needlessly, and
`make deny` passes with no exceptions. The alternative, a
hand-written codec with no dependency, is recorded in the master
plan's *Future work*.
