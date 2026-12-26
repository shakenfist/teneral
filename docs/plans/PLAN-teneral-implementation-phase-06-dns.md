# Teneral implementation phase 6: the DNS front-end

## Planning effort

High, on three of this repository's own criteria at once. This
phase parses and emits bytes from the network, it decides which
network a request belongs to, and it adds resources to the binding
store and to the API's shape. It also does something no phase so
far has done: it makes one network's *names* visible, where every
earlier phase dealt in addresses. Two networks may legitimately
use the same address, and they may equally legitimately use the
same name -- `printer.lan` in both -- so the isolation property
this project exists for has a second axis from this phase onward.

Review effort: high. A DNS answer served from the wrong network's
zone is a silent cross-network information leak, and it is worse
than a wrong address: an address that does not work is noticed in
minutes, while a name that resolves to somebody else's host is a
working connection to the wrong machine. A forwarder cache shared
between networks is the same bug in a place no test looks.

## Scope

**In.**

- A DNS front-end, in a new crate `teneral-dns`, authoritative for
  each network's own names and forwarding the rest, with DNSSEC
  off throughout -- built on `hickory-server` 0.26.4, whose
  composition phase 1d proved.
- Zones and static records in the binding store, as
  `docs/api-design.md` already specifies them: a zone is
  `(network, suffix)` and a static record is
  `(network, name, type, rdata)`.
- Per-network upstream resolvers, which is what makes forwarding
  opt-in per network rather than a global switch.
- Forward records projected from the store: a binding's hostname
  and a lease's, with the projection being a read of the store per
  query rather than a cache the front-end holds.
- The name a DHCP client asks to be called: stored on the lease
  where its network accepts client-supplied names, subject to the
  three collision rules in decision 7, and echoed in the ACK as
  the reference implementation was measured doing.
- PTR, answered from the arrival interface's own prefix.
- The hygiene behaviours the master plan's sketch names:
  `local=` (which falls out of a per-network zone), and the
  `domain-needed` and `bogus-priv` equivalents on the forward
  path.
- UDP and TCP on port 53, both handed to hickory as already-bound
  sockets, which is the shape phase 8's `setns` needs.
- Wiring into `teneral serve --dns-interface`, the capability set
  it needs, and what the daemon does when asked to serve DNS and
  cannot.
- The lab: redeploy `playbooks/linux-bridge-lab-debian-13.yml`,
  measure the reference implementation's DNS side -- which nobody
  has ever measured -- then run teneral in the same deployment and
  compare.
- The differential rig extended to a second protocol: a DNS
  subject, a DNS fixture shape, and the cases the lab produces.

**Out, with the reason.**

- **DNSSEC, in either direction.** Out of the whole project so
  far and not revisited here. A validating forwarder is a
  different product and an authoritative signer needs key
  management this project has no answer for.
- **AAAA and `ip6.arpa`.** Out of the whole plan, per the master
  plan's open question 6. Note that this is not the same as
  ignoring the type: an AAAA query for a name the zone holds must
  be answered NODATA and not NXDOMAIN, which is decision 11 and a
  test rather than an omission.
- **Namespaces and `setns`.** Phase 8. Decision 4 states the one
  thing this phase must not do to that phase, and the socket
  hand-off is chosen for it.
- **A cache in front of the store.** Decision 3 declines it and
  decision 14 says what would reopen the question, with the
  measurement that would decide it.
- **Zone transfer, in either direction.** `AxfrPolicy::Deny`,
  which is what phase 1d's spike used. There is no secondary and
  no notify, so a serial is bookkeeping with no consumer; decision
  9 says what it is derived from anyway and why that is free.
- **The `metrics` feature of `hickory-server`.** Decision 15
  turns it off, reversing phase 1d's feature list with a reason,
  and puts the DNS counters in the diagnostics the daemon already
  serves.
- **A DNS front-end that writes anything.** A query never creates
  a record, never extends a lease and never writes an event. The
  crate takes a read-only view of the store and decision 2 makes
  that structural rather than a rule somebody remembers.
- **DNS over TLS, DNS over HTTPS, and any listener that is not
  port 53.** No consumer has asked, and each brings a TLS stack
  into a tree that has none; see decision 16 on the feature set.
- **Packaging and the unit file.** Phase 7, as for DHCP.
- **Content blobs, TFTP and metadata.** Phase 10.

## What the survey found

The master plan's phase 6 sketch is four lines, and this is the
unusual case where the sketch is almost entirely right and the
*tree around it* is what has moved. Everything below was checked
against the tree and against the running infrastructure on
2026-11-29. Corrections are made at their source in the same
commit as this plan; each finding says where.

**1. The lab phase 5 left running on purpose is gone.** Phase 5's
execution notes record deployment `lbrlab-1795723089` as
"left running on purpose: a re-measurement is two commands while
it is up and impossible once it is gone"
(`PLAN-teneral-implementation-phase-05-dhcpv4.md:1460`). There is
no such instance: `sf-client instance list` returns sixty-two
instances on `sfcbr` and not one name matches `lbr`, in any
namespace. Something reaps them, and nothing in the plan said so.
So phase 6 redeploys, which also means its rows are scoped to a
third deployment with a third kernel and dnsmasq package version.
Corrected at source: phase 5's note now records that the lab did
not survive, and the master plan's *Future work* entry about
measuring the DNS side says the lab must be redeployed rather than
reused. **The practical consequence for this phase is decision 1:
the lab comes first, not last.**

**2. Nobody has measured the reference implementation's DNS side,
and the master plan already says so.** `docs/provenance.md` holds
forty rows and every one of them is DHCP or network-namespace
behaviour; there is no row whose id contains `dns`. The *Future
work* entry is accurate and names this phase: the hosts-file
quirks, what `--local`, `domain-needed` and `bogus-priv` do to a
query, which DNS files a SIGHUP re-reads, and the shape of a reply
for a name the server does not hold are all unmeasured. Nothing to
correct; the entry was right.

**3. The store holds no zones and no records, and the API
schema says so in a comment that reserves the numbers.** The
tables are network, attachment, address range, binding, lease,
token and the event log; `grep -i zone` over
`teneral-store/src/migrations/` matches two comments and no
column. `EventKind` has exactly five variants
(`teneral-store/src/history.rs:130`) and a test asserts that the
string `zone` does **not** parse as one (`:1089`) -- which is the
store saying, in a test, that this phase has not happened yet.
`ResourceKind` in `teneral-api/proto/teneral.v1.proto:183` stops
at five with the comment "6 onwards is held for the kinds a later
phase adds -- zones, static records, projected records and content
blobs". So the API anticipated this phase and left it room.
Nothing to correct.

**4. `docs/api-design.md` already specifies the resource model
this phase builds, and the phase file is written against that
document rather than against the master plan's paragraph.** Its
resource table (`:252`) gives Zone as `(network, suffix)` written
by an operator, Static record as `(network, name, type, rdata)`
written by an operator, and Projected record as
`(network, name, type)` written by **nobody**. Its *Names are
facts about bindings* section (`:435`) carries the rule that
matters most: forward and reverse records for a client are a
projection and cannot be written, and there is no global name
lookup -- asking what `printer.lan` resolves to without naming a
network is an error rather than a search. This is the same
relationship phase 3 had with that document and it is why decision
2 and decision 3 are shaped as they are.

**5. The sketch's "records registered from DHCP leases" is not
reachable without new work, because a lease has no name.** The
`lease` table is network, address, holder kind and value, lease id,
acquired-at, expires-at and cursor
(`teneral-store/src/migrations/0004_leases.sql:80`) -- no
hostname. Only a *binding* has one
(`teneral-store/src/model.rs:137`). And the name the client itself
asks for is parsed and then discarded: `Request::hostname` exists
at `teneral-dhcp/src/wire/request.rs:141`, and `grep -rn
'\.hostname' teneral-dhcp/src` finds it read by five assertions in
two test files and by nothing else. `docs/dhcpv4.md` does not
mention the client's host name anywhere, in either direction, so
teneral also does not echo option 12 in an ACK although
`dhcp-ack-echoes-the-clients-host-name` records the reference
implementation doing exactly that. Phase 5 neither used the field
nor wrote a deferral for it, so nothing in the tree says it was a
choice. This is the largest premise correction in the survey and
decision 7 is the answer; the master plan's *Future work* gains
nothing for it, because this phase closes it rather than deferring
it.

**6. Phase 5 already tells every DHCP client that teneral is its
resolver.** Option 6 in an answer is "the interface's own address"
(`docs/dhcpv4.md:148`), because that is what the reference
implementation does with nothing else configured and teneral has
nothing else to configure. So the daemon as shipped hands out a
nameserver address that nothing is listening on. That is not a
defect to file -- it is the correct answer to give, and this phase
is what makes it true. It does mean phase 6 is not optional before
a real deployment: phase 7 cannot put this on the operator's own
network until the resolver it advertises exists.

**7. There is no domain name anywhere, and option 15 is
deliberately absent.** The `network` table is `name`,
`cursor_seq` and `lease_seconds`
(`0002_resources.sql:38`, `0009_lease_time.sql:56`). A domain
name is in `docs/dhcpv4.md`'s deferred list. The zone resource
supplies the suffix this phase needs, which leaves the question of
whether DHCP should then serve option 15 from it; decision 8
answers it.

**8. `hickory-server` 0.26.4 is now the latest release, and
`hickory-proto` 0.26.4 is already in the lockfile.** Phase 1d
spiked against 0.26.3. `dhcproto` 0.15.0 depends on
`hickory-proto ^0.26.1`, which resolves to 0.26.4 today
(`Cargo.lock:327`), and crates.io reports 0.26.4 as the newest
`hickory-server`. So the version to adopt is 0.26.4 and it adds no
second copy of `hickory-proto` -- the twenty-seven crates phase 5
noted arriving a phase early for the domain-name options are the
ones this phase wanted. The tree has no `rustls`, `ring` or
`aws-lc` in it, and decision 16 is about keeping it that way.

**9. The 0.26 API from the spike is the API to use, and two of its
properties decide this phase's shape.** There is no `Authority`
trait; the pieces are `zone_handler::{Catalog, ZoneHandler,
ZoneType, AxfrPolicy}`, `store::in_memory::InMemoryZoneHandler`,
`store::forwarder::{ForwardConfig, ForwardZoneHandler}` and
`server::Server`, and the spike's working `main.rs` is quoted
verbatim in the phase 1 file at
`PLAN-teneral-implementation-phase-01-research-spikes.md:684`.
Fall-through is *positional*: `Catalog::find` walks labels off the
query name and the forwarder is registered at the root, which
makes one `Catalog` per network the natural shape and is decision
4. And `Server::register_socket` takes an already-bound
`tokio::net::UdpSocket`, which is exactly the hand-off a socket
created inside a network namespace needs -- so phase 8 inherits a
seam rather than a rewrite.

**10. Unlike DHCP, this phase's whole datapath is testable in the
repository's own test target, and that reverses phase 5's
structural argument rather than extending it.** `make test` runs
with `--network none`, as the invoking uid, with no added
capabilities and one interface
(`docs/development.md:24`). DNS needs no socket below the IP layer
-- so the `EPERM` that shaped phase 5's three layers does not
apply -- and the container *can* bind a privileged port, because
it has a network namespace of its own where
`net.ipv4.ip_unprivileged_port_start` is zero (`:31`). What
`--network none` does forbid is reaching a real upstream resolver,
so every forwarder test points at a stub the test itself binds on
loopback. Decision 2 takes the consequence: the layering here is
chosen for the store boundary and not for an untestable socket,
because there is no untestable socket.

**11. The differential rig is DHCPv4-shaped below its generic
layer, and its own documentation already anticipates this.**
`teneral/tests/differential/` has generic `corpus.rs`,
`compare.rs`, `subject.rs`, `provenance.rs` and `fixture.rs`
beside protocol-specific `dhcpv4.rs` and `frame.rs`, and all
thirteen corpus cases are named `dhcpv4-*`. The case format's
fixture is Ethernet, BOOTP fields and options one per line
(`docs/differential-rig.md:232`). The page already says the
capture command is "port 67 or port 68 (or 53, for DNS)" (`:59`),
so the intent was there; the shape is not. Decision 12 says how a
DNS case is carried.

**12. `scripts/check-store-trait.sh` and
`scripts/check-api-docs.sh` are run by nobody.** Both exist, both
are referred to by phases 3's, 4's and 5's definitions of done,
and `grep -rn` over `.pre-commit-config.yaml`, the `Makefile` and
`.github/workflows/` finds neither. `ci.yml` runs `pre-commit run
--all-files`, which reaches `check-rust.sh` and
`check-wrapped-strings.sh` and not these two. They are the gates
on exactly what this phase does -- a store method that does not
name its network, an operation in the schema that the reference
page does not document -- so step 6d wires both into
`.pre-commit-config.yaml`, which is a two-hook change and makes
them CI-enforced for free.

**13. Nothing else in the sketch is stale.** `hickory`,
authoritative plus forwarding, the three dnsmasq equivalents and
DNSSEC off all hold. The phase is larger than the sketch implies,
but it is larger because of findings 3, 5 and 11 -- resources that
do not exist, a name that is thrown away and a rig that speaks one
protocol -- rather than because the sketch was wrong.

## Decisions

### 1. The lab comes first, and one deployment serves both ends

Phase 5 ran its lab at step 5g, second from last, because phase 1
had already measured the DHCP behaviours it needed. Nothing about
the DNS side has ever been measured (finding 2), and the master
plan's own *Future work* says the cheapest time to take those
measurements is in a redeployed lab "rather than from a crate's
behaviour after the fact". A phase that implemented first would be
choosing its wire behaviour from `hickory`'s defaults and then
looking for evidence, which is the order this repository's
provenance rule exists to forbid.

So 6a deploys the lab and measures the reference implementation,
and the deployment then **stays up** for the rest of the phase so
that 6h can run teneral on the same two bridges and compare
against captures taken from the same package versions. That is one
approval for one deployment rather than two, and it removes the
cross-deployment scoping caveat that phase 5 had to write.

Finding 1 is the caution: phase 5 made the same bet and lost it.
So 6a's write-up records the deployment identifier, the kernel and
the dnsmasq package version, and 6h's brief begins by checking the
instance still exists and redeploying if it does not. The phase
tears the lab down when 6h is done, rather than leaving it up for
a phase that will find it gone.

### 2. A `ZoneHandler` over the store, not an `InMemoryZoneHandler` kept in step

This is the central decision of the phase and the one most likely
to be argued with, so the alternative is stated first. The obvious
build is phase 1d's spike: an `InMemoryZoneHandler` per network,
populated from the store and rebuilt or patched as the store
changes -- which the control API's watch primitive makes easy,
since it delivers a snapshot, an in-sync marker and then every
change with a cursor.

This phase does not do that, for three reasons that compound.

`AGENTS.md` says a front-end holds no per-network state of its own
and that anything it needs to remember belongs in the store. An
`InMemoryZoneHandler` per network is a per-network cache of the
store, and the invariant is not a style preference: it is there
because the project's first premise is that a wrong answer is
silent. A stale record is precisely the "stale reservation"
failure that premise names, and a cache-invalidation defect
produces one with no error anywhere.

Second, a lease can be revoked by a single API call, and a lease
is the shortest-lived thing this phase projects. A cache whose
correctness depends on a watch stream being healthy puts the
freshness of an authoritative answer behind the liveness of a
subscription -- and phase 4 built disconnection of a reader that
falls behind, so "the stream dropped me" is a normal event rather
than an exceptional one.

Third, the DHCP front-end already answers from a store read per
request, and it does so for the same reason. Two front-ends with
opposite caching stories is two sets of reasoning to maintain and
one of them will be wrong.

So `teneral-dns` implements `hickory_server::zone_handler::
ZoneHandler` itself, over a read handle on the `BindingStore`, and
a query is a store lookup. The forwarder stays hickory's, because
forwarding is not a projection of anything we hold.

The cost is a store read per query, and decision 14 says how it is
measured and what would reopen this.

### 3. Projection is a read, and a record is never written

Following from decision 2 and from `docs/api-design.md`: a forward
or reverse record for a client is computed from a binding or a
lease at query time. There is no record row for it, no event when
it changes, and no API operation that creates one.

**This decision originally gave `ResourceKind` a value for a
projected record, so that a consumer could watch one, and that was
wrong.** A projected record's event *is* the event of the binding
or the lease it derives from -- that is what being a projection
means -- so a kind of its own would be a subscription a consumer
could ask for and never receive anything on, which is worse than
not offering it. Step 6b took the three kinds the store actually
holds and left 9 onward reserved -- for content blobs, and for
nothing else: a reservation for a projected record would contradict
the "never" above, which is the contradiction step 6d found in this
very paragraph's first draft and corrected in the schema.
`docs/control-api.md` says plainly that a projected record will
never have a write operation at all. A consumer that wants to
know when a name changes watches bindings and leases, which is
where the change happens.

This is also why the DNS front-end takes a read-only view: the
only writes in this phase are the operator's, through the API, and
one on the DHCP side (decision 7). A query that could write would
let an unauthenticated byte on the wire change what another client
is told, which is the whole of this project's threat model in one
sentence.

### 4. One `Catalog` per network, and the socket is what picks it

Finding 9: hickory's fall-through is positional, so a `Catalog`
holding this network's zone handler at its suffix and this
network's forwarder at the root *is* the per-network answer. A
socket is created per served interface, an interface belongs to
exactly one network and the database refuses a second claim on it
(`0002_resources.sql:46`), so the path from a datagram to a
`Catalog` has no lookup in it that could choose wrongly: the
socket carries the network.

That is a stronger isolation story than DHCP's, where one decider
serves every socket and the network is a parameter, and it should
be stated in `docs/dns.md` as such. It is also the property phase 8
must not break: the socket is created inside its namespace and
handed to the runtime already bound, which is what
`Server::register_socket` takes, so the namespace variation changes
where the socket is made and nothing else.

The bound this accepts: a daemon serving N networks holds N
catalogs, N forwarders and N resolver caches. For the home case N
is one; for Shaken Fist's it is in the hundreds, which is a
footprint to measure in phase 8 and not here. Written up in
*Future work*.

**What this decision left out, and the lab found: the socket has to
name its interface.** "The socket carries the network" is true of
dispatch and silent about how the socket comes to exist. Two
interfaces in one namespace holding the same address -- which is the
lab's topology and Shaken Fist's -- cannot both bind `10.0.0.1:53`:
the second fails `EADDRINUSE` and the daemon refuses to start. Each
socket must be given `SO_BINDTODEVICE` before it binds, which the
DHCP datapath already does and which also settles the reply's egress,
because two equally specific routes cover the shared prefix. It is
measured as `sock-same-address-port-needs-bindtodevice`. Nothing in
the repository's own tests could have found this: the build container
has one interface.

### 5. Forwarding is opt-in per network, by configuring upstreams on it

There is no configuration file, so upstream resolvers are store
state. They go on the **network**, as a child collection, for the
reason `AGENTS.md` gives: state is per-network unless there is a
stated reason it is not, and two networks legitimately want
different upstreams -- a home network's ISP resolver and a tenant
network's nothing at all.

A network with no upstreams configured does not forward. That is
the Shaken Fist case exactly: `docs/api-design.md` records that
DNS there "is usually switched off entirely" (`:164`), and a
network that is authoritative-only needs no switch, just an empty
collection. It is also the safe default, because the alternative
-- inheriting the host's `/etc/resolv.conf` -- would make a tenant
network a resolver for whatever the host can reach, configured by
nobody.

What such a network answers for a name outside its zones is
decision 10.

### 6. A zone carries its suffix and a TTL, and everything else is derived

Phase 5's lesson, applied: the store gained one column -- the
lease time -- and every other option in an answer is derived from
the arrival interface. The same discipline here. A zone row is
`(network, suffix)` plus a TTL for the static records in it, and
that is all.

The SOA is derived: MNAME is the zone's own suffix, RNAME is
`hostmaster.<suffix>`, and the five timers are fixed values. 6a
measures what the reference implementation emits and 6b takes that
answer where it is informative; where it is not, the fallback above
is what ships, with an RFC-cited row rather than an observed one.

**Measured, and the fallback was right.** 6a found the reference's
declared authoritative zone emitting exactly this shape -- MNAME the
zone apex itself rather than a host inside it, RNAME `hostmaster.`
prepended to the apex -- so the derivation above is observed
behaviour rather than this plan's invention
(`dns-authoritative-zone-soa-fields`). The timers come with it:
refresh 1200, retry 180, expire 1209600, minimum 600, at a record
TTL of 600. 6b ships those five numbers rather than choosing its
own, because a measured value and an invented value cost the same
and only one of them has a row. Note also what the same step found
about the *other* configuration: a domain the reference merely
serves locally has no apex SOA at all
(`dns-local-domain-has-no-apex-soa`), which is why decision 11 had
to be split.
Nothing secondary exists to consume a refresh or a retry, so these
are the fields of a record that must be well-formed rather than
parameters anybody tunes. A zone that one day needs them gains
columns then, driven by the consumer that asked.

The projected records' TTL is **not** the zone's TTL; it is
decision 13.

### 7. A client's own name is accepted where its network says so, and never wins

Finding 5 is the gap. The answer has four parts and the first is
the one that makes the rest safe.

**The network opts in.** A column on the network says whether
client-supplied names are accepted. Default off. This is the
`--dhcp-ignore-names` equivalent the sketch asks for under a
different name, and it is a column rather than a daemon flag
because it is per-network state and because Shaken Fist's answer
differs from the home network's: Shaken Fist writes the name it
wants into a binding and should never let a guest choose one.

**The name is stored on the lease.** A `hostname` column on the
`lease` table, written by the DHCP front-end when it grants or
renews, from `Request::hostname` which already exists and is
already discarded.

**It never overrides operator-written data, and never takes a
name already held.** In order: a static record's name wins over
everything; a binding's hostname wins over any lease's; between
two leases, the one that holds the name keeps it. The loser gets
**no name at all** rather than a mangled one -- no `-2` suffix, no
truncation -- because a client that silently became
`laptop-2.lan` is a worse outcome than a client with no name, and
because inventing a name is inventing a fact about a machine.

**It is one label, and it is validated before it is stored.** A
client-supplied name containing a dot, an octet outside
`[A-Za-z0-9-]`, a leading or trailing hyphen, or more than 63
octets is refused *as a name* and the lease is granted anyway --
the same shape phase 5 chose for an option whose value will not
decode (`dhcp-undecodable-option-value-still-answered`). The
zone's suffix is appended; a client cannot place itself in another
zone because it cannot send a dot.

And the ACK echoes the name back, which the reference
implementation was measured doing
(`dhcp-ack-echoes-the-clients-host-name`) and which teneral does
not do today. It is echoed only where the name was accepted,
because echoing a name that was refused tells the client something
untrue.

**6a measured the reference doing the opposite, and the rule
stands anyway.** This is the phase's one outright contradiction, so
it is stated plainly. The reference implementation gives the name to
the *latest* claimant: the incumbent's lease line loses its name to
the absent-value `*`, the forward name moves to the newcomer's
address, a reverse lookup of the incumbent's address becomes
NXDOMAIN and is then forwarded upstream, **both** clients are
acknowledged with option 12 carrying the name -- so the dispossessed
one is told it holds a name it has just lost -- and nothing is logged
about any of it, with DHCP and query logging both on
(`dns-client-name-collision-dispossesses-the-incumbent`).

Teneral will not do that, and the measurement is the argument for
the divergence rather than against it. What was measured is a name-
hijack primitive: any client on the link can take any other client's
DNS name by asking for it, silently, and can then watch the victim's
address be reverse-looked-up on the public internet. Against a
project whose premises are that the input is hostile and
unauthenticated and that a wrong answer is silent, reproducing it
would be reproducing the defect. `docs/differential-rig.md` already
has the mechanism for this: a deliberate divergence is asserted
rather than deleted. So 6c keeps the incumbent's name, and 6h
carries a case that asserts the difference against the measured
bytes, citing that row. The echo follows: teneral echoes option 12
only where the name was accepted, where the reference echoes it to
both.

One further divergence from the same step, smaller and in the same
direction. A name the reference has in its DHCP hosts file with an
address beside it is **absent from the zone until a lease exists for
it** (`dns-dhcp-host-name-absent-without-a-lease`). Teneral's
equivalent of that file is a binding, and a binding's hostname is in
the zone whether or not the client has ever appeared -- which is most
of what makes a reservation worth configuring. Asserted, not copied.

The counter-argument, which should be heard: this puts an
attacker-controlled write into the authoritative name space in the
same phase that introduces the name space, alongside this phase's
other two novelties -- an unproven custom `ZoneHandler` and the
first TCP listener in the tree. A reviewer could reasonably want it
as its own phase. The back brief offers exactly that split. The
reason it is here is that without it a dynamic client has no name,
which is the single most common thing a home network is asked --
"what address is my laptop on" -- and phase 7 is the home IPAM.
Shipping a DNS front-end that cannot answer it, when the field is
already parsed and sitting in a struct, is a gap that would be
noticed immediately by the first user.

### 8. DHCP serves option 15 from the zone, and only where there is one zone

Finding 7. Once a network has a zone, the domain name option has a
non-invented source, and a client that gets `laptop` as its name
and no domain cannot form a FQDN. So an answer carries option 15
with the zone's suffix where the network has exactly one zone, and
carries no option 15 where it has none or more than one.

More than one is a refusal rather than a choice, for the same
reason an interface with two addresses is a refusal in phase 5: a
server that picked one of two suffixes would answer differently
depending on row order, and answering inconsistently is worse than
not answering. The choice is logged once per network at startup,
not per packet.

This makes the measured nine-option set ten where a zone exists.
That is a wire-visible change to the DHCP front-end, so it needs
its own provenance row from 6a -- what the reference
implementation emits for option 15 and where in the order -- and a
differential case. If 6a cannot measure it, option 15 is not
shipped and the deferral is written up; the phase does not guess at
an ordering.

**Measured, so it ships.** Option 15 comes **tenth, immediately
after option 6**, read from the replies' own options in wire order
-- a 300-octet OFFER carrying ten -- and in an ACK that also echoes
the client's host name it is eleventh, with option 12 following it
(`dns-domain-name-option-position`). So the order is settled and 6g
has a position rather than a guess.

### 9. The serial is the zone's cursor, because the store already has an order

A SOA needs a serial. The store has a total order over every change
-- that is what the event log is for -- so a zone's serial is the
cursor sequence of the most recent change affecting it. No
generator, no column, no bookkeeping, deterministic in a test, and
monotonic by construction.

It is free because nothing consumes it: AXFR is denied, there is
no secondary and no NOTIFY. What the decision really buys is the
absence of a serial-management bug in a field no consumer reads.
The bound is that a cursor sequence exceeding `u32::MAX` would
wrap, which is written into `docs/dns.md` with the arithmetic that
says when: at a million writes a day, something over eleven
thousand years.

**"Monotonic by construction" was wrong, and step 6e found it.**
The serial is the greatest cursor sequence among the zone row and
the static records inside it, so **deleting the newest record
lowers it**. A serial that goes backwards is a real protocol defect
wherever anything compares serials, and here nothing does -- no
AXFR, no NOTIFY, no secondary -- so what this costs is not a bug
today but a latent one for whichever phase adds a secondary. The
master plan's *Future work* carries it with the two fixes that
would close it. The decision stands: a serial nothing reads is not
worth a column, and the alternative that is genuinely monotonic --
the store's own global cursor -- advances on every write anywhere,
which would make a future secondary re-transfer every zone on
every unrelated change.

### 10. An authoritative-only network answers REFUSED outside its zones

A network with no upstreams (decision 5) is asked for
`www.debian.org`. Three candidate answers: forward it anyway from
somewhere, return SERVFAIL, or return REFUSED.

REFUSED is the honest one. The daemon is not a recursive resolver
for that name and has been configured not to be; SERVFAIL claims a
failure where there is a policy, and a client retrying a SERVFAIL
will retry forever. REFUSED tells a client to use another
resolver, which is the true statement.

6a measured it, and REFUSED is what the reference does too, with
nothing on the uplink and its own names still answered
authoritatively in the same configuration
(`dns-no-upstream-answers-refused`). It also carries something this
decision had not thought of: an EDNS Extended DNS Error of 14, "Not
Ready", which turns a refusal into a diagnosable one. 6f emits EDE
14 beside the REFUSED if hickory exposes it cheaply, and records
that it did not if it does not -- worth having, not worth a fight.

**It does not, so it does not ship.** Two blockers, both verified in
the crate source rather than inferred. `hickory-proto` 0.26.4's
`EdnsCode` stops at `Chain` and has no extended-error variant, so an
EDE could only go out as `Unknown(15)` with hand-built bytes; and,
decisively, the response's EDNS is built inside
`Catalog::handle_request` from the request's own, with only NSID
insertable, and a `ZoneHandler` returns a lookup result and never
touches it. Emitting one means wrapping the server's
`ResponseHandler` and rebuilding every message, which is not cheap
and is not this phase. The REFUSED itself is measured and shipped;
the diagnosable extra is in *Future work*.

### 11. A type the zone does not hold is NODATA, not NXDOMAIN

The distinction is the one that breaks clients when it is wrong. A
name that exists in the zone with an A record and no AAAA must be
answered NOERROR with an empty answer section and the zone's SOA
in the authority section. NXDOMAIN says the name does not exist,
which makes a client give up on every type at once, and with IPv6
out of this plan (open question 6) an AAAA query for a local name
is the common case rather than an edge one.

Phase 1d's spike already measured the sibling behaviour and it is
the reason it was worth running: a name *inside* the local zone
that does not exist came back as an authoritative NXDOMAIN rather
than being leaked to the forwarder. Both halves get a test, and
both get rows.

**6a confirmed the NODATA and split the authority section off it.**
NODATA is measured against the bytes: a forty-three octet reply,
flags word `0x8180` with the `aa` bit clear, counts `0/0/1` whose
one additional is the query's own EDNS OPT, and nothing forwarded
(`dns-aaaa-for-a-only-is-nodata`). But "with the SOA in the
authority section" is not what the reference does when it is merely
serving a domain locally: there the authority section is empty, `aa`
is clear, and a miss is an unauthoritative and uncacheable NXDOMAIN
(`dns-local-miss-is-unauthoritative-nxdomain`). The SOA and the `aa`
bit appear only in its *declared* authoritative configuration, where
both a miss and a wrong type carry them
(`dns-authoritative-zone-miss-carries-the-soa`).

Teneral follows the authoritative shape, and that is a choice rather
than a copy. A teneral zone is a resource an operator created, with
a suffix and a TTL; the daemon is authoritative for it by
construction, and there is no configuration in which it is merely
forwarding-with-exceptions. Answering without `aa`, or without the
SOA that tells a resolver how long the denial is good for, would be
disclaiming an authority it actually has -- and it is what phase 1d
measured hickory doing anyway. So the two rows are cited for
different things: the NODATA row for the status and the counts, the
authoritative-zone row for the `aa` bit and the authority section.
`docs/dns.md` says that the merely-local configuration behaves
differently, so that nobody later reads the difference as a bug.

### 12. The rig gains a protocol, and the generic half is what proves the split

Finding 11. `teneral/tests/differential/` already separates the
corpus, the comparison, the subject registry and the provenance
check from `dhcpv4.rs` and `frame.rs`. A DNS case therefore adds
`dns.rs` beside `dhcpv4.rs` and a fixture shape of its own, and
touches the generic modules only where they assume a frame.

A DNS fixture is the query and the reply as DNS wire bytes with a
decoded rendering beside them, not an Ethernet frame: the exchange
is ordinary unicast UDP between two addresses that both exist, so
there is nothing below the IP layer worth carrying. The comparison
is field-wise over the header flags, the counts, each section's
records and the TTLs, and reports every difference rather than the
first -- which is what phase 5 built the comparison to do.

**Expect a length difference that is not a defect.** Step 6e
measured hickory writing an answer's owner name uncompressed, so a
`printer.lan` A reply is 56 octets where a compressing server's is
45. A case comparing whole datagram lengths against a dnsmasq
capture fails on that alone, so the length is either declared
divergent with this as its reason or compared only where both
implementations encode the same way. Message compression is
optional in RFC 1035 section 4.1.4 and a conforming receiver must
accept either form, so this is a divergence to assert rather than a
bug to fix.

A case names its protocol, and the harness refuses a case whose
protocol it has no subject for. That is the check that keeps a
third protocol in phase 10 from being added by copying.

### 13. A projected record's TTL is zero, and a static record's is the zone's

A name projected from a lease can stop being true at any moment:
an operator revokes the lease through the API and the address
belongs to nobody. A resolver that cached that name for the zone's
TTL would answer from its cache after the fact, and a client
holding a cached answer for a revoked lease is the silent wrong
answer this project is organised around.

So a record projected from a lease carries TTL 0. A record
projected from a *binding* is operator-written and changes only
when an operator changes it, so it carries the zone's TTL, as a
static record does.

**6a measured the zero and found no support for the split.** A name
the reference serves locally is answered with TTL 0, with
`--local-ttl` unset, which is the default
(`dns-local-name-authoritative`); a PTR for the same address is TTL
0 too (`dns-reverse-from-a-lease-and-a-record`). So the first half of
this decision is observed behaviour. The second half is not: the
reference uses one TTL for a whole configuration rather than one per
record origin -- 0 for a locally-served domain and 600 for a
declared authoritative zone -- so a *static* name there is TTL 0 as
well, and nothing was measured that distinguishes a projected record
from a configured one.

That is absence of evidence rather than evidence against, and the
reason is structural: the reference has no API, so it has no
revocation, so it has no reason to care which of its records can
stop being true between one query and the next. Teneral does. The
split therefore stands as **teneral's own policy** and is documented
as such in `docs/dns.md` -- the same treatment `docs/api-design.md`
gives the parts of the selector precedence that no RFC specifies.
The lease half carries the measured row; the binding half carries
no observed row and must not pretend to, because a row that claimed
it would be claiming a measurement nobody took.

### 14. The store read per query is measured, not asserted

Decision 2's cost. A DNS query rate is higher than a DHCP one by
orders of magnitude, and SQLite behind an async trait on the
store's own threads is an unmeasured quantity at that rate.

6h records a measured figure from the lab: queries per second
sustained for a local name and for a forwarded one, with the
method. It is a number in the plan rather than a gate, because
there is no target to meet -- the home case is a handful of
queries a second and anything at all suffices.

What the number is *for* is deciding the deferral honestly. If it
comes back poor, the entry in *Future work* is a per-network cache
invalidated by the cursor the watch primitive already delivers --
which is the design decision 2 declined, with the measurement that
would justify revisiting it. If it comes back comfortable,
the entry says so and the question is closed.

### 15. The DNS counters go in the diagnostics, and hickory's `metrics` stays off

Phase 1d enabled `hickory-server`'s `metrics` feature in the spike
and recommended noting it, on the grounds that free counters are
worth knowing about and that "the master plan demands that changes
say how they would be detected in the field". The feature does not
ship in this phase, and this reverses that.

The reason is that phase 1d also found the exporter is phase 7's
choice, not this phase's. A feature that pulls the `metrics` crate
into the tree and is read by nothing is a dependency with no
consumer, and `cargo deny` reviews the tree this phase leaves
behind. Meanwhile the daemon already answers a `Diagnostics`
request over the API, which is where an operator asks a running
daemon anything today.

So the DNS counters are fields on `Diagnostics`: queries answered
authoritatively, queries forwarded, queries refused, and -- the one
that matters -- a counter of answers refused for having come from
the wrong network, the DNS sibling of `cross_network_answers`. That
last is the alarm shape phase 4 chose and the comment at
`teneral.v1.proto:755` explains: a counter that is always zero in a
correct system is a better alarm than any dashboard. Fields 8-15
of that message are held for other things (the comment at `:763`
says what for), so these take 16 onward. Phase 7 turns hickory's feature on if its exporter wants
it.

### 16. The feature set keeps TLS out of the tree

The tree has no `rustls`, `ring` or `aws-lc` today (finding 8).
`hickory-server` with `default-features = false` and only what
forwarding needs is what keeps it that way, and every DoT/DoH/QUIC
feature brings a TLS stack and its crypto provider -- which is a
supply-chain surface, a licence surface and a build-time cost, for
a transport no consumer has asked for.

6e's brief establishes the minimal feature set empirically rather
than copying the spike's: start from `default-features = false`
with nothing, add only what fails to compile, and record the final
list with what each feature was needed for. `make deny` over the
result is what proves no GPL or AGPL crate arrived, and the crate
count is recorded the way phase 5 recorded `dhcproto`'s.

### 17. A reverse query for our own prefix never leaves, held or not

6a found a leak in the default, and it is worth its own decision
because the rule it implies is stronger than either configuration
the reference offers.

By default the reference forwards a reverse query for an address
**inside its own served prefix** when it holds no record for it:
one datagram out, an NXDOMAIN back
(`dns-reverse-for-an-unheld-own-address-is-forwarded`). That tells
whoever the upstream is which of one's own addresses are unused, one
query at a time. Its `bogus-priv` behaviour does stop it, by
suppressing RFC1918 reverse queries wholesale including the server's
own prefix (`dns-private-reverse-forwarded-unless-refused`) -- which
works only because an address it *does* hold data for is answered
from that data first.

Teneral does not need the wholesale rule to get the safe outcome,
because it knows the prefix from the arrival interface. So: a PTR
for an address inside that prefix is answered from the store and
never forwarded, whether or not anything holds it -- an unheld one
is an authoritative NXDOMAIN. That is *not* quite the shape decision
11 gives a forward miss, and the difference is deliberate: a reverse
denial carries `aa` and an **empty authority section**, with no SOA.
A reverse zone here is derived from an interface's prefix rather than
configured, so it has no row, no suffix, no TTL and no position to
derive a serial from -- an SOA for it would be four invented facts --
and `dns-reverse-from-a-lease-and-a-record` measured the reference
emitting exactly that: NXDOMAIN, `aa` set, empty authority. Step 6f
flagged this as a departure from this decision's first wording, and
the measurement is why the wording changed rather than the code.
`bogus-priv` then covers only what is left:
RFC1918, CGNAT and link-local space *outside* the prefix. Two rules
instead of one, and neither of them leaks the addressing plan.

**What the prefix does not settle is what to answer, and the store
cannot answer it yet.** This decision, and the sketch it came from,
treated PTR as falling out of the arrival interface -- which is true
of whether to answer and false of what with. A reverse answer has
the same three sources a forward one has, and only two of them can
be reached by address: a lease by its own primary key, a static
record by the index 6b added for exactly this, and a binding **by
nothing at all**, because a binding is keyed by its selector and its
address is an ordinary column with no index over it. A reservation
whose whole purpose is to give a machine a fixed address and a name
must answer that address's PTR with that name, so this is a gap
rather than a scoping choice.

So 6f adds migration 0012 with `binding_by_address (network,
address)`, network-leading like every other index here, and a
`published_address` probe on the read handle that mirrors
`published_name`: the same precedence asked from the other side,
returning the same `NameAnswer` so that a reverse record derived
from a lease gets decision 13's lifetime without a second question.
One rule, asked two ways, in the one place the rule lives. The
alternative -- scanning every binding in the network per query --
puts a table walk on the datapath of a protocol this phase is
already serving from a database.

## Step plan

Sequential, every step, for the reasons phase 5's table gives:
one worktree, one build image, one `target/`. The order is also a
dependency order -- nothing can be implemented before it is
measured, nothing can be served before the store holds it, and the
rig cannot compare before there is something to compare.

This is the largest phase in the plan so far. The natural split
point, if it is wanted, is 6c: see the back brief.

| Step | Effort | Model | Isolation | Brief for sub-agent |
|------|--------|-------|-----------|---------------------|
| 6a | high | opus | none | The lab and the measurement. **Do not deploy anything until the management session confirms the back brief's first gate has been answered yes** -- this step touches real infrastructure. Read decision 1 and findings 1 and 2 first. Then: `cd ~/src/private/homelab-deployments-lfs`, `git pull`, and deploy `playbooks/linux-bridge-lab-debian-13.yml`, whose topology is already what this phase wants -- two Linux bridges, four endpoints, two groups deliberately sharing `10.0.0.0/24` with each gateway at `10.0.0.1/24`. Read `docs/linux-bridge-lab.md` first; experiments 1 to 6 are DHCP and this step adds experiment 7, following their shape exactly. **Nothing here reads dnsmasq's source.** This is observation of a running program and the write-up says so, which is the whole provenance story; `docs/differential-rig.md` sections *The rig must not run dnsmasq* and *How a captured pair gets into the corpus lawfully* are the rules and they are not negotiable. Record every command and its actual output, and the deployment identifier, kernel version and dnsmasq package version, because the rows are scoped to them. Measure, each with `dig` and a `tcpdump -w` capture on port 53: (i) a local name from `--dhcp-hostsfile` or `--host-record`, answered authoritatively -- the flags, the TTL and the SOA's fields; (ii) a name *inside* the local domain that does not exist -- NXDOMAIN or a forward, and the authority section; (iii) an AAAA query for a name that has only an A -- NODATA or NXDOMAIN, which is decision 11 and the one most likely to surprise; (iv) a PTR for an address a lease holds and one for an address in the prefix that nothing holds; (v) a forwarded name, with and without `--domain-needed`, and a single-label name with each; (vi) a reverse query for RFC1918 space outside the network's own prefix, with and without `--bogus-priv`; (vii) `--no-resolv` with no `server=`, asked for a public name -- REFUSED, SERVFAIL or something else, which is decision 10; (viii) which DNS files a SIGHUP re-reads, by `strace` on the signal as experiment 4 did for DHCP; (ix) what a DHCP answer carries for option 15 when `--domain` is set, and **where in the option order**, which decision 8 needs; (x) whether a client-supplied option 12 name appears in the zone, and what happens when two clients send the same name -- decision 7's collision case. For each, add a row to `docs/provenance.md` in this repository with a `Row id` beginning `dns-`, the behaviour, `Observed, dnsmasq <version>` and a citation into `docs/linux-bridge-lab.md`. Retain the captures outside the repository beside their digests, as phase 5 did. **Leave the lab running** and record its identifier in this plan's execution notes. A behaviour that cannot be measured in this topology is reported as unmeasured rather than guessed, and the decision that depended on it falls back to what the decision says. Commit subject: "Measure the reference implementation's DNS side." |
| 6b | high | opus | none | Zones, static records and upstream resolvers in the store. Read decisions 5, 6, 9 and 10, finding 3, `docs/binding-store.md` in full, and `docs/api-design.md`'s resource table at `:252` and *Names are facts about bindings* at `:435` -- that document is the specification and this step is written against it, not against the master plan's paragraph. Add migration `0010_zones.sql`, following `0009_lease_time.sql`'s shape for a STRICT table and a registered migration (`teneral-store/src/schema.rs`), taking the schema to 10. Three tables: `zone` keyed `(network, suffix)` with a TTL column; `static_record` keyed `(network, name, type, rdata)` per the api-design table, where including the rdata in the key is deliberate because one name legitimately holds several; and `upstream_resolver` keyed `(network, address)`. Every one references `network` with `ON DELETE RESTRICT`, as every child in this schema does, and every index leads with the network -- read `0002_resources.sql:46` and the comment above `lease_by_holder` in `0004_leases.sql:98` for why that is the single most important property here and what the alternative key would silently permit. Add the model types beside `Binding` at `teneral-store/src/model.rs:129`, the trait methods on `BindingStore` (`store.rs:142`) and `ReadHandle` (`:689`), and three `EventKind` variants at `history.rs:130` with their `as_str` strings `zone`, `static-record` and `upstream-resolver` -- note the test at `history.rs:1089` asserts `zone` does *not* parse and must now be changed to a kind that still does not exist. **Every mutating method takes the actor** and returns the cursor it was assigned; `scripts/check-store-trait.sh` is the mechanical check and its verb list may need the new write verbs added in this same commit. Every test uses two networks holding the same suffix *and* the same name, which is this phase's signature case and is stronger than two networks holding one address. Also: validate a suffix and a record name on the way in, which `ops.rs:1615` explicitly defers to "the zones that publish it" -- that is this step. Update `docs/binding-store.md` in this commit rather than leaving a page that says the store holds no zones. Commit subject: "Hold zones, records and upstreams in the store." |
| 6c | high | opus | none | The name a client asks for. Read decision 7 in full, finding 5, the `dhcp-ack-echoes-the-clients-host-name` and `dhcp-undecodable-option-value-still-answered` provenance rows, and 6a's row from measurement (x). Migration `0011_client_names.sql`: a `hostname` column on `lease`, and a column on `network` saying whether client-supplied names are accepted, defaulting to off -- follow `0009`'s shape, including its backfill, and take the schema to 11. Then the store side: the three collision rules in precedence order (static record over binding over incumbent lease), implemented where the name is *read* rather than where it is written, so that a binding configured after a lease took the name takes it back without a sweep. Validation per decision 7: one label, `[A-Za-z0-9-]` with no leading or trailing hyphen, at most 63 octets, no dot -- refused as a name while the lease is still granted. Then `teneral-dhcp`: `Request::hostname` at `teneral-dhcp/src/wire/request.rs:141` is currently read by nothing outside tests; pass it to the decision layer, store it on grant and renewal where the network accepts names, and echo option 12 in the ACK **only** where it was accepted. The echo is a wire-visible change, so `teneral/tests/differential/` gets a case and the provenance row is the measured one. Two networks, the same name, both clients: each keeps its own, and that is the test. Commit subject: "Let a client ask to be named." |
| 6d | high | opus | none | The new resources over the wire. Read `docs/control-api.md` in full and decision 3. **Step 6b already did part of this row, because the compiler demanded it**: `ResourceKind` 6, 7 and 8 exist, the `Resource` oneof carries their messages, the converters are written and `teneral watch --kind` accepts them. Do not redo that work, and do not add a projected-record kind -- decision 3 explains why it must not have one. What is left for you is the operations. Messages and operations for the three writable resources, following `CreateBindingRequest` (`:908`) and `UpdateBindingRequest` (`:927`) for the shape, including the expected-cursor field and the reason the comment above `ListNetworksRequest` gives for one message per operation. **A projected record has no write operation**, and the refusal of one is a test: decision 3 is the reason, and a reviewer should reject a handler that creates a record. Which capability each operation needs goes in the one exhaustive `match` in `teneral-api` with no default arm, as `AGENTS.md` requires. The watch primitive delivers the new kinds; a projected record's event is the event of the binding or lease it derives from, and the page says so rather than implying a second event. Add `Diagnostics` fields 16 onward per decision 15 -- note 8 to 15 are held for other things and the comment at `:763` says what. Add client subcommands for every new operation: `teneral/src/cli.rs` and `client.rs`, and the test that names every operation in the schema rather than counting subcommands must still pass. Then the two gates finding 12 found unwired: add `scripts/check-store-trait.sh` and `scripts/check-api-docs.sh` as hooks in `.pre-commit-config.yaml`, which makes them CI-enforced because `ci.yml` runs `pre-commit run --all-files`. Both must pass, and `check-api-docs.sh` means `docs/control-api.md` is updated in this commit. Commit subject: "Serve zones and records over the control API." |
| 6e | xhigh | opus | none | The DNS crate, and the question that could reshape the phase. Read decisions 2, 4, 11 and 16, and `PLAN-teneral-implementation-phase-01-research-spikes.md:684` onward -- the spike's working `main.rs` is quoted verbatim there and is the only tested example of this API in the project. **Establish the `ZoneHandler` trait's exact signature from the crate source in the build image before writing anything else**, and make a handler that answers one hard-coded name, served over loopback in a test. If a custom handler cannot be satisfied over an async store -- because the trait's lifetimes, its `Send` bounds or its return type will not take one -- **stop and report to the management session** rather than reaching for an `InMemoryZoneHandler` and a cache: decision 2 explains why that is a different phase shape rather than a fallback, and the risks section names it. Then: create `teneral-dns` with `publish = false`, `rust-version.workspace = true`, the workspace lints inherited, `teneral-store` as a dependency and **not** `teneral-api` -- read the comment in `teneral-dhcp/Cargo.toml:28` onward, which says why that line is load-bearing and what checks it. `hickory-server = "0.26.4"` with the feature set established empirically per decision 16, each feature recorded with what needed it. The handler answers forward A queries for a network's zone from the store: a static record, then a binding's hostname, then a lease's, with the precedence 6c implemented. Authoritative NXDOMAIN for a name in the zone that does not exist, NODATA with the SOA in the authority for a type the name does not hold (decision 11), and the SOA itself from decision 6 with the serial from decision 9. One `Catalog` per network per decision 4. Every test: two networks, the same zone suffix, the same name, different addresses -- and each gets its own. `make test` has loopback and may bind a privileged port but has **no network** (`docs/development.md:24`) and **no test may bind a listener in a process that spawns children** (`AGENTS.md`); read `stale_socket` in `teneral/tests/daemon.rs` for what that rules out. Commit subject: "Answer a network's own names from the store." |
| 6f | high | opus | none | The forwarder, PTR and the hygiene rules. Read decisions 5, 10 and 13, and 6a's rows for measurements (iv), (v), (vi) and (vii). One `ForwardZoneHandler` per network, built from that network's upstream resolvers and registered at the root of its `Catalog` so that `Catalog::find` reaches it by walking labels off the query name -- the mechanism finding 9 describes. **One forwarder, and therefore one resolver cache, per network, never shared**: a cache keyed by name and shared between networks is this phase's signature leak, because a split-horizon name legitimately resolves differently in two networks, and the test is two networks whose stub upstreams return different answers for the same name. A network with no upstreams answers REFUSED outside its zones (decision 10). PTR: answered authoritatively for an address inside the arrival interface's own prefix, read from the interface as phase 5 reads the mask -- `docs/dhcpv4.md`'s paragraph on reading an interface's address being observation rather than state is the precedent and the reasoning carries over. `domain-needed`: a single-label query is not forwarded, and is answered NXDOMAIN. `bogus-priv`: a reverse query for RFC1918, CGNAT or link-local space outside the network's own prefix is not forwarded, and is answered NXDOMAIN. `local=` needs no code, because a per-network zone's miss is already authoritative -- say so in the documentation rather than implementing it twice. Every forwarder test points at a stub upstream the test binds on loopback itself, because `make test` runs `--network none`; a test that reaches a real resolver is a test that fails in CI. **The stub binds a distinct loopback address on port 53, not an ephemeral port**: 6b keyed an upstream resolver `(network, address)` with no port column, so a resolver is always reached on 53. `127.0.0.0/8` is all local and the build container's unprivileged ports start at zero, so `127.0.0.2:53` and `127.0.0.3:53` are two stubs. The master plan's *Future work* carries the column that would remove the constraint. Commit subject: "Forward what is not ours, refuse the rest." (the subject this row first carried was fifty-nine characters, and the convention wraps it at fifty) |
| 6g | high | opus | none | The daemon. Read decision 4 and 8, and `teneral/src/cli.rs:41` (`ServeArgs`) and `teneral/src/dhcp.rs` for the pattern -- particularly the judgement beside `after()` that phase 5's review produced, which carries the approved network name rather than returning a yes, so a caller cannot answer from a name the judgement did not approve. Add `--dns-interface` (repeatable, mirroring `dhcp_interface` at `cli.rs:113`) and `--dns-port` (mirroring `dhcp_port` at `:121`, and existing for the same reason: a test must not take a well-known port). Per served interface: resolve the interface to the network that claimed it, build that network's `Catalog`, bind UDP **and TCP** on the interface's address, and hand both to `hickory_server::Server` via `register_socket` and `register_listener` -- already-bound sockets, which is the seam phase 8 needs and the reason this shape is chosen. TCP is the first listening TCP socket in this tree; `ARCHITECTURE.md` currently says the daemon "listens on no TCP port" and that sentence becomes false in this commit. Refuse to start when `--dns-interface` names an interface no network has claimed, naming it, as phase 5 does for DHCP. The startup line names, per served interface: the network, the namespace, the derived address and prefix, the zone suffixes, the upstream count and whether client names are accepted. `teneral serve` with no `--dns-interface` behaves exactly as before, proved by phase 5's and phase 4's own daemon tests passing unchanged. Option 15 per decision 8, which touches `teneral-dhcp`: the zone's suffix where the network has exactly one zone, nothing where it has none or several, logged once per network at startup, in the order 6a measured -- and if 6a could not measure the order, option 15 is not shipped and the deferral is written into the master plan's *Future work*. The capability set for DNS alone is `CAP_NET_BIND_SERVICE` and nothing else: no `AF_PACKET`, so no `CAP_NET_RAW`, which is worth stating because it is less than DHCP needs. Commit subject: "Serve DNS on the interfaces an operator names." |
| 6h | high | opus | none | The lab again, and the rig. Read decisions 1, 12 and 14. **Check the lab from 6a still exists before anything else** -- `sf-client instance list` and grep for the identifier 6a recorded -- and redeploy if it does not, saying so in the execution notes, because finding 1 is that this has already happened once. Run teneral in it serving DNS on both overlapping `10.0.0.0/24` networks from one process, as the uid 1000 holding `cap_net_bind_service` and nothing else, with a zone on each network holding the same suffix and the same name at different addresses. Capture `dig` from a client in each namespace and confirm each gets its own network's answer; read the DNS counters and the wrong-network counter from the running daemon and record them. Then extend the rig per decision 12: `teneral/tests/differential/dns.rs` beside `dhcpv4.rs`, a DNS fixture shape (query and reply as wire bytes with a decoded rendering, no Ethernet frame -- decision 12 says why), a field-wise comparison over header flags, counts, each section's records and the TTLs that reports every difference, and a `protocol` key on a case with the harness refusing a case whose protocol has no subject. Turn 6a's captures into cases, each citing the `dns-` rows it is evidence for; the harness already fails a case citing no row or a row not in the table. Record the measurement decision 14 asks for: sustained queries per second for a local name and for a forwarded one, with the method. Then **tear the lab down** and confirm it is gone. Commit subject: "Compare teneral's DNS bytes with dnsmasq's." |
| 6i | medium | sonnet | none | Documentation and fold-back. This step writes no front-end code. (1) `docs/dns.md`: the front-end as a reference for somebody with no plan in hand -- the shape (a `ZoneHandler` over the store, one `Catalog` per network, and why the socket is what picks it), what is answered authoritatively and what is forwarded, the zone resource and what is derived from it rather than configured, the SOA and the serial with the wrapping arithmetic decision 9 names, the projected records and their TTL with the revocation argument, the client-supplied name with its opt-in and its three collision rules, REFUSED for an authoritative-only network, the `domain-needed` and `bogus-priv` equivalents, NODATA against NXDOMAIN, the capability set and how to run it by hand, and the limits -- no DNSSEC, no AAAA, no zone transfer, no DoT or DoH. (2) `ARCHITECTURE.md`: the front-end layer's second member exists, and two sentences there are now false and must be corrected rather than appended to -- "DNS, TFTP and the metadata service are not built" and the control plane's "it does not serve zones, records or content blobs, which the store does not hold, and it listens on no TCP port". This is a shape change, so it belongs there. (3) `AGENTS.md`: only conventions that changed -- a fifth crate, and the rule that a name is a projection and never a row. Nothing else; every line there costs context on every task. (4) `docs/development.md`: the new crate in the layout, and that a DNS test may bind a privileged port on loopback but may not reach an upstream, so a forwarder test carries its own stub. (5) `docs/differential-rig.md`: the rig speaks two protocols, what a DNS case carries and how it differs from a DHCPv4 one. (6) Fold back into the master plan: phase 6's row, the *Future work* entries this phase closes or rewrites -- the "nobody has measured dnsmasq's DNS side" entry, which this phase closes -- and new entries written **in full** rather than named: the per-network footprint decision 4 accepts, the store-read-per-query figure decision 14 produced with what it implies, the client-name questions decision 7 did not answer (a name released when a lease lapses, a name that collides across a binding added later), and anything 6a could not measure. Commit subject: "Document the DNS front-end." |

## Risks and mitigations

**A custom `ZoneHandler` cannot be implemented over the async
store.** This is the phase's one real technical unknown: phase 1d
proved hickory's own handlers compose, not that a third-party
handler can be written against an async data source. If the
trait's bounds will not take one, decision 2's whole argument has
no implementation. Mitigation: 6e's first act is a handler
answering a constant, before any store code exists, so the answer
arrives in the first hour of the step rather than the last. If it
is no, the step stops and reports; the management session then
decides between a cursor-invalidated cache and a different library,
and that is a re-plan rather than a patch.

**A name served from the wrong network's zone.** The signature
failure, on a new axis -- the same *name* in two networks, which no
earlier phase could produce. Mitigation: every test from 6b
onward uses two networks holding the same suffix and the same name,
the `Catalog` is per network so the mix-up has no path (decision
4), the lab runs both at once, and the wrong-network counter from
decision 15 is read after the lab run and recorded.

**A forwarder cache shared between networks.** The same leak in
the one place a per-network `Catalog` does not obviously cover,
because the cache is inside hickory's resolver rather than in our
code. Mitigation: one forwarder per network, constructed per
network and never from a shared resolver; and 6f's test is two
networks whose stub upstreams answer the same name differently,
which fails loudly if a cache is shared.

**The lab measurement comes back thin.** The lab boots no guest
and its topology is two flat bridges, so some DNS behaviour may not
be reproducible there. Mitigation: 6a's brief enumerates ten
specific measurements rather than asking for a survey; each
decision that depends on one states its fallback; and an
unmeasured behaviour is implemented from the RFC with an RFC-cited
row, which `docs/provenance.md` already supports as a distinct
kind of row from an observed one. The failure to avoid is a row
that claims observation it does not have.

**The phase is large, and 6c is a second attack surface.** Nine
steps, three new store resources, two new listening socket kinds,
a new crate, a new rig protocol and an attacker-controlled write.
Mitigation: the order is a dependency order so a stop after any
step leaves a coherent tree, and the back brief offers the split at
6c explicitly. The management session reviews each step's diff
before the next begins, which is the shared execution model and is
the only check these steps get before the lab.

**A client takes a name it should not have.** Decision 7's rules
are the mitigation and the risk is that they are implemented in the
wrong place: implemented on the write path, a binding configured
after a lease took a name would not take it back. Mitigation: 6c's
brief says the precedence is implemented where the name is *read*,
and the test is a binding created after the lease.

**TCP changes the daemon's exposure.** The first listening TCP
socket in the tree, on a port every scanner knows, in a process
that holds every network's data. Mitigation: it is bound to the
served interface's own address rather than the wildcard, hickory
owns the connection handling, and `ARCHITECTURE.md`'s claim that
the daemon listens on no TCP port is corrected in 6i rather than
left to be discovered.

## Definition of done

Every item is checkable, and the management session runs it rather
than ticking it.

1. `make test` passes, and the count is recorded in the execution
   notes alongside phase 5's 375 so the change is visible.
2. `make lint` is clean with `-D warnings`, including the
   standalone `cargo check --frozen -p teneral-store` that exists
   because workspace feature unification would otherwise put
   `spawn_blocking` back within the store's reach.
3. `make deny` reports advisories, bans, licences and sources ok
   with `exceptions` still `[]`, over a tree that now includes
   `hickory-server` and whatever it brings, and the crate count
   the DNS subtree adds is recorded -- measured, not copied from
   this plan.
4. `pre-commit run --all-files` passes, and it now runs
   `check-store-trait.sh` and `check-api-docs.sh`, which
   `grep -rn` over `.pre-commit-config.yaml`,
   `.github/workflows/` and the `Makefile` could not find before
   this phase.
5. No `rustls`, `ring`, `aws-lc` or other TLS or crypto provider
   **is compiled**, proved by `cargo tree --workspace -e normal`
   and by no such crate appearing in a build's compile lines, and
   the `hickory-server` feature list in `teneral-dns/Cargo.toml`
   carries a comment per feature saying what needed it. This item
   said "appears in `Cargo.lock`" until step 6e showed that to be
   the wrong test: `hickory-proto`'s `std` feature carries the weak
   reference `"ring?/std"`, which enables ring's own `std` only if
   something else has already enabled ring -- nothing has -- but
   cargo records a lockfile entry for the referenced optional
   dependency regardless. `ring` and `untrusted` are therefore in
   `Cargo.lock` and in no build, which was verified at
   `hickory-proto-0.26.4/Cargo.toml:99` rather than inferred.
6. The schema version is **12**, the migrations are forward-only,
   and a store created by 0001-0009 opens, reports no zones, and
   reports client-supplied names as not accepted, without an
   operator writing anything. This item said 11 until the phase ran:
   0010 is the zones and 0011 the client names, as planned, and 0012
   is the index that lets a binding be found by its address, which
   arrived when decision 17 was extended after step 6e -- a reverse
   answer has the same three sources a forward one has, and a
   binding was reachable only by its selector.
7. `scripts/check-store-trait.sh` passes over the new methods,
   reports each as network-scoped and cursor-returning, and a copy
   of the trait with a new write's `network` parameter removed
   still fails it.
8. `scripts/check-api-docs.sh` reports every operation documented
   and every documented operation present, and fails when one of
   this phase's operations is removed from either side.
9. Every operation in the schema is reachable from the debugging
   client, asserted by the existing test that names them rather
   than by counting subcommands, and the lab in 6h was configured
   and inspected with that client and nothing else.
10. `teneral-dns` depends on `teneral-store` and not on
    `teneral-api`, checked by reading its `Cargo.toml` and by
    `cargo tree -p teneral-dns` showing no `teneral-api`.
11. No API operation creates, updates or deletes a projected
    record, asserted by a test that sends one and is refused, and
    the DNS front-end holds a read-only view -- a write method
    called from `teneral-dns` does not compile.
12. Two networks holding the same zone suffix **and the same
    name** at different addresses: each query is answered from its
    own network, for a static record, a binding's hostname and a
    lease's, and for a PTR of the same address in both.
13. Two networks whose stub upstreams answer one name differently
    each receive their own upstream's answer, repeatedly and in
    both orders, which is the test that a resolver cache is not
    shared.
14. A name in a zone that does not exist is an authoritative
    NXDOMAIN with the zone's SOA in the authority section, and is
    not forwarded -- asserted against the bytes.
15. A name that exists with an A and no AAAA answers NOERROR with
    an empty answer section and the SOA in the authority, for an
    AAAA query, and the test name says which of NODATA and
    NXDOMAIN it is pinning.
16. A single-label query is not forwarded and answers NXDOMAIN; a
    reverse query for RFC1918 space outside the network's prefix
    is not forwarded and answers NXDOMAIN; a reverse query for an
    address *inside* the network's own prefix that nothing holds is
    not forwarded either, per decision 17; and in each case the
    stub upstream records having been asked nothing.
17. A network with no upstream resolvers answers REFUSED for a
    name outside its zones, and the row records whether that
    matches the reference implementation or diverges from it
    deliberately.
18. A record projected from a lease carries TTL 0 and one
    projected from a binding carries the zone's TTL, asserted
    against the reply bytes rather than against the builder's
    inputs. The lease half cites `dns-local-name-authoritative`;
    the binding half cites no observed row, and `docs/dns.md`
    states it as teneral's own policy with the revocation argument,
    because no measurement distinguishes the two.
19. A zone's SOA serial equals the cursor sequence of the most
    recent change affecting it, and changes when a record in it
    changes.
20. A client-supplied name is stored only where its network
    accepts them, is refused as a name while the lease is still
    granted when it contains a dot or an illegal octet or exceeds
    63 octets, and is echoed in the ACK only where it was
    accepted -- each with a test whose name says which input it
    carries.
21. A binding configured *after* a lease took the same name takes
    the name back, with no sweep and no restart, which is the test
    that decision 7's precedence lives on the read path.
22. Two clients in one network sending the same name: the
    incumbent keeps it and the other has no name at all -- not a
    suffixed one -- and only the incumbent's ACK echoes option 12.
    This is a measured divergence from the reference, which gives
    the name to the newcomer and echoes it to both, so the rig
    carries a case asserting the difference and citing
    `dns-client-name-collision-dispossesses-the-incumbent`.
23. The daemon refuses to start when `--dns-interface` names an
    interface no network has claimed, and the refusal names it.
24. The daemon's startup line names, per served interface, the
    network, the namespace, the derived address and prefix, the
    zone suffixes, the upstream count and whether client names are
    accepted -- read from a real run, not from the source.
25. `teneral serve` with neither `--dns-interface` nor
    `--dhcp-interface` behaves exactly as phase 5 shipped it,
    proved by phase 4's and phase 5's own daemon tests passing
    unchanged.
26. A DHCP answer carries option 15 with the zone's suffix where
    the network has exactly one zone and no option 15 where it has
    none or more than one, in the position 6a measured -- or
    option 15 is not shipped and the deferral is in *Future work*
    in full.
27. The lab was deployed, teneral served DNS for both overlapping
    networks through one process as an unprivileged uid holding
    `CAP_NET_BIND_SERVICE` alone, and a `dig` from a client in
    each namespace got its own network's answer, with the client's
    own output recorded rather than teneral's.
28. The DNS wrong-network counter is zero in the diagnostics after
    the lab run, read from the running daemon, and the other DNS
    counters are non-zero in the proportions the run implies.
29. Every new provenance row cites an RFC section or a named
    observed-behaviour test; each **observed** row is cited by at
    least one case, and the rig fails a case citing a row that
    does not exist.
30. The rig carries at least one `dns-*` case that is `compared`
    rather than `pending`, a deliberately wrong field in the
    subject makes it fail naming that field, and a case naming a
    protocol with no registered subject is refused.
31. `docs/dns.md` exists and states the shape, the zone and what
    is derived, the serial and its bound, the projected TTL and
    why, the client-name policy, REFUSED, the two hygiene rules,
    the capability set, and the limits.
32. No document says DNS is unbuilt or that the daemon listens on
    no TCP port: `grep -rn 'not built\|no TCP port' ARCHITECTURE.md
    docs/` returns only accurate sentences.
33. Every deliberate divergence from the reference this phase
    ships is asserted somewhere rather than deleted -- the name
    collision, the echo to one client rather than both, a binding's
    name being in the zone with no lease, and the authoritative
    shape of a local miss -- each with the row it diverges from
    named, which is what `docs/differential-rig.md` requires.
34. The master plan's phase 6 row and every *Future work* entry
    this phase closes or rewrites are updated, and each new
    deferral is written in full rather than named.
35. Nothing this phase started is still running: no teneral
    process on this host, no container, no `cargo` on the host,
    and the lab torn down and confirmed gone.

## Back brief

My understanding of this phase, and the points that need an answer
before a step runs.

The phase builds a DNS front-end on `hickory-server` 0.26.4, whose
composition phase 1d already proved, and it does three things
beyond that: it teaches the store about zones, static records and
upstream resolvers, which it has never held; it uses the name a
DHCP client asks for, which phase 5 parses and throws away; and it
extends the differential rig to a second protocol. Nine steps,
strictly sequential, one commit each, reviewed in this session. The
lab comes first because nothing about the reference
implementation's DNS side has ever been measured, and this
repository does not ship a wire behaviour without a row.

The structural choice is that a query is a store read. The DNS
front-end implements hickory's `ZoneHandler` over the binding
store rather than keeping an `InMemoryZoneHandler` populated from
it, so there is no cache to go stale -- which matters here because
a lease can be revoked by one API call and a stale authoritative
answer is exactly the silent wrong answer this project is
organised around. The cost is a store read per query, and the
phase measures it rather than asserting it is fine.

Four things want your answer.

**The lab.** Step 6a deploys
`playbooks/linux-bridge-lab-debian-13.yml` to real infrastructure
on `sfcbr` and takes ten measurements of dnsmasq's DNS side, and
6h runs teneral in the same deployment. Without it the phase ships
a front-end whose wire behaviour has no provenance, which the
project's own success criteria say is incomplete. I will not deploy
anything until you say so. Note that the lab phase 5 deliberately
left running is gone -- I checked, and there is no `lbrlab`
instance on `sfcbr` -- so this is a fresh deployment either way.

**Whether 6c should be its own phase.** Decision 7 lets a DHCP
client ask to be named, gated per network, never overriding
operator-written data and never taking a name already held. It
belongs to this phase because without it a dynamic client has no
DNS name, which is the most common thing a home network is asked
and phase 7 is the home IPAM. The argument against is that it puts
an attacker-controlled write into the authoritative name space in
the same phase that introduces the name space, next to this
phase's other two novelties -- a custom `ZoneHandler` and the
first TCP listener in the tree. Splitting it out gives a
seven-step phase 6 and a small phase 6b afterwards; the cost is
that phase 7 arrives before it unless the order changes.

**TCP on port 53.** This is the first listening TCP socket in the
tree, and `ARCHITECTURE.md` currently states as a property that
the daemon listens on none. I think it belongs in: a resolver
without TCP fails on an answer that does not fit a datagram, and
that failure is in the field rather than in a test. The
alternative is UDP only, with truncation and a written-up
deferral, which is one less socket class for phase 8 to carry
through `setns`.

**Hickory's `metrics` feature** (decision 15). Phase 1d enabled it
in the spike and recommended noting it. I am turning it off and
putting the DNS counters on the `Diagnostics` message instead,
because the exporter is phase 7's choice and a feature nothing
reads is a dependency with no consumer. That reverses a phase 1
recommendation, which is why it is here rather than only in the
decision.

## Execution notes

**2026-11-29, AEDT. The back brief was answered, and all four
points went the way the plan proposed.** The lab may be deployed.
TCP on port 53 stays in, so `ARCHITECTURE.md`'s claim that the
daemon listens on no TCP port becomes false in 6g and is corrected
in 6i. Hickory's `metrics` feature stays off and the DNS counters go
on the `Diagnostics` message, which is decision 15 and reverses a
phase 1d recommendation. And this session may push the branch and
open the pull request once the definition of done passes, which is
why 6i does not stop to ask. The one point that was settled before
the phase was committed -- whether step 6c should be a phase of its
own -- was answered on 2026-11-29 in favour of keeping it here.

**2026-11-29, AEDT. Step 6a: the reference implementation's DNS
side is measured, for the first time in this project.** Deployment
`lbrlab-dns-1795946093`, from `playbooks/linux-bridge-lab-debian-13.yml`,
on dnsmasq 2.91-1+deb13u2 and kernel `6.12.118+deb13-amd64`. All ten
measurements were taken and none came back unmeasured; nineteen
`dns-` rows are in `docs/provenance.md` and experiment 7 is in the
lab repository's `docs/linux-bridge-lab.md`, with twenty-seven
packet captures retained outside both repositories beside their
digests. Five of the uplink captures are byte-identical empty files,
which is not a defect but the measurement: it is how "nothing left
the box" was recorded for five of the ten. The lab is left running
for 6h.

Three decisions met evidence that did not match them, which is what
taking the measurements first was for.

Decision 7 was **contradicted outright**: the reference gives a
contested name to the latest claimant, dispossesses the incumbent
silently, echoes option 12 to both clients and logs nothing. The
decision stands and is now argued from the measurement rather than
in the abstract -- what was measured is a name-hijack primitive, and
a reverse lookup of the victim's address then goes to the public
internet. 6h asserts the divergence rather than deleting it.

Decision 11 was **half contradicted**. NODATA is confirmed against
the bytes. "With the SOA in the authority section" is not what the
reference does for a domain it merely serves locally -- empty
authority, `aa` clear, an uncacheable NXDOMAIN -- and appears only in
its declared authoritative configuration. Teneral follows the
authoritative shape because a teneral zone is a declared zone, and
the decision now cites two rows for two different claims.

Decision 13 is **unsupported rather than wrong**. The reference uses
one TTL per configuration and not one per record origin, so its
static names are TTL 0 too and nothing measured distinguishes a
projected record from a configured one. The split stands as
teneral's own policy, documented as such, because the reference has
no API and therefore no revocation to protect against.

Three decisions were confirmed, two of them exactly: decision 6's
SOA derivation, which turns out to be observed behaviour rather than
this plan's invention, and whose five timers 6b now ships rather
than choosing its own; and decision 10's REFUSED, which also carries
an EDNS Extended DNS Error of 14 the decision had not thought of.
Decision 8's option 15 is measured at tenth, immediately after
option 6, so it ships with a position rather than a guess. And one
finding was large enough to become decision 17: by default the
reference forwards a reverse query for an address inside its own
prefix that it holds no record for, which leaks the addressing plan
upstream one address at a time.

Two deviations in getting there. The playbook needed
`PYTHONPATH` pointed at the `client-python` checkout, because
`shakenfist_client` now lives only in a pipx venv that
`/usr/bin/python3` cannot see; the first run failed with
`No module named 'shakenfist_client'`. And `bind9-dnsutils` and
`strace` are not in the lab role's package list, so both were
installed by hand and the write-up records the versions used --
`strace` has been a hand-install since experiment 4 in phase 1. The
role's package list is fixed in the lab repository as part of this
step rather than left for the next deployment to rediscover.

The management session's review changed two provenance rows and
nothing else. `dns-reverse-from-a-lease-and-a-record` claimed that
an unheld address in the server's own prefix is NXDOMAIN without
saying that the measurement was taken with `--bogus-priv` set, which
is what kept it local -- read on its own, which is how a row is read
when a test cites it, it contradicted the row immediately after it.
And `dns-local-name-authoritative` gave TTL 0 without saying that
`--local-ttl` was unset, which matters because decision 13 turns on
that number. Both now name their configuration.

**2026-11-29, AEDT. Step 6b: the store holds zones, records and
resolvers, and it could not stop at the store.** Migration
`0010_zones.sql` takes the schema to 10 with three STRICT tables,
each keyed network-first and each referencing its network with
`ON DELETE RESTRICT`. 394 tests pass, up from 375.

The step reached into `teneral-api`, and that was forced rather than
elective. `teneral-api/src/proto.rs` and `src/resource.rs` both match
the store's `EventKind` exhaustively and with no default arm, so
three new variants stop that crate compiling; and because a store
event has to map to a `ResourceKind` and a `Resource` state to reach
the wire at all, the proto's reserved numbers 6, 7 and 8 and their
messages had to arrive with them. So the commit carries the parts of
6d that the compiler demanded -- the kinds, the messages, the
converters and the `--kind` values on `teneral watch` -- and 6d keeps
the operations, the capability arms and the CLI subcommands. The
alternative was stub arms written in one commit and rewritten in the
next, which is a worse diff and a worse history.

Six design judgements the step made and this session accepted. A
reverse lookup is served by an index on `(network, type, rdata)`,
network-leading, because `(type, rdata)` alone would answer a PTR
with whichever network's row the engine reached first -- and two
networks legitimately hold one address. `RecordData` is an enum, so
a type and a payload that disagree are unrepresentable rather than
merely refused. A name is canonicalised on the way in and not
refused for its case, which is required anyway because a query name
arrives from the wire in whatever case the sender chose. A write
refuses a bad name while a read answers empty, which is the
asymmetry that keeps an unauthenticated byte from reaching an error
path. There is no update operation for a record or a resolver,
because every non-bookkeeping column of each is in its key. And two
rules are enforced inside the transaction rather than above it: a
record outside every zone is refused, and a zone with records inside
it refuses to be removed and names one. Without the first, a record
can be configured and never answered.

Two judgements were accepted with a cost, and both are now in the
master plan's *Future work* rather than only in the code: a static
record can only be an address record, so the off-network alias
`docs/api-design.md` uses as its example of a static record is not
writable yet; and an upstream resolver has no port, which is why
6f's stub upstreams bind distinct loopback addresses rather than
ephemeral ports. That constraint is written into 6f's brief so the
step is not surprised by it.

`ARCHITECTURE.md` was corrected in this commit rather than left to
6i. The step flagged it and left it, which was the plan's
instruction, but two of its sentences became false the moment the
migration landed -- the store's paragraph listing what it holds, and
the control plane's claim that it does not serve zones "which the
store does not hold". Phase 5 set the precedent for this: a false
sentence is not left standing for six steps because a later step
owns the file. The control-plane sentence is written to be true as
of this commit rather than as of the phase's end, so 6d and 6g will
each revise it again.

**2026-11-29, AEDT. Step 6c: a client can ask to be named, and the
divergence from the reference is now asserted in bytes.** Migration
`0011_client_names.sql` takes the schema to 11 with a `hostname` on
the lease and `accept_client_names` on the network, defaulting off,
and both backfilled into the existing event states on 0009's
argument that each is retroactively true. 416 tests pass, up from
394.

The precedence is on the read path, as decision 7 required, in
`ops::client_name_holder` with its lease arm in `lease::name_holder`.
The test that proves it is
`a_binding_configured_after_a_lease_took_the_name_takes_the_name_back`:
the binding is written *after* the lease has taken the name, the very
next read answers from the binding, and deleting the binding returns
the name to the lease -- with no sweep, no restart and no lease
revoked. A store that had settled the question at write time could
not produce that answer.

The step did something the plan did not ask for and that is worth
more than what it did ask for. Three differential cases previously
*declared* `option-codes` and `payload-length` divergent, because
dnsmasq echoed the client's host name and teneral did not. Those
fields now **compare**, along with `option-12` itself, so teneral's
acknowledgement is byte-identical to the captured dnsmasq exchange
at 316 octets except for `siaddr`, which stays a declared
divergence. Two fields moved from "we differ here" to "we match
here", which is a strictly stronger claim than the rig made before.

The management session checked that the new comparison has teeth
rather than trusting that it passes. Corrupting one octet of the
echoed name in `push_name` -- the last octet to `X` -- was caught by
all three cases, each naming the exact bytes expected against the
bytes produced. The file was restored from a copy taken before the
mutation, not with `git checkout`, and the suite is green again at
416 with thirteen cases.

Nine judgements the step made and this session accepted. The store
*drops* a name where the switch is off rather than refusing it, so
an operator toggling the switch cannot cost a client its address.
The switch is applied on the read as well, so turning it off stops
names already stored without a sweep. Only a live lease holds a
name. Two bindings sharing a name answer with both addresses,
because operator-written data is a set rather than a precedence. A
label is answered under every zone the network publishes, which is
deliberately *not* what decision 8 does with option 15 -- there only
one suffix can be sent so more than one zone is a refusal, where
here both can be answered and choosing one would depend on row
order. An operator's record holding a label takes it in every zone.
The echo is decided by a read after the write, which follows from
the precedence living there. And `teneral_api::Observation` carries
an `#[allow(clippy::large_enum_variant)]` whose comment makes the
right argument: the lint's remedy is to box the large variant, which
is the common one, so it would put an allocation in the path of
every event to save stack on the rare one.

The judgement most worth questioning is that a renewal carrying no
option 12 clears the name, so a client that stops sending one stops
having one. A client whose implementation sends the option on a
first grant and omits it on renewal would silently leave DNS
mid-lease. It is accepted, and for a firmer reason than the one in
the documentation: clearing the name produces a *resolution
failure*, which the person whose laptop stopped answering notices,
while keeping a stale name produces an answer that is quietly wrong
-- and this project is organised around the second being worse than
the first. Both measured clients carry the option on renewal, which
is why the renewal case can compare it at all.

**2026-11-29, AEDT. Step 6d: the names are configurable over the
wire, and two gates that were running on nothing now run on every
commit.** Thirteen operations -- create, delete, list and get for
each of the three resources, plus update for a zone's TTL, since
every other column of a record and a resolver is in its key. All
thirteen are network-scoped, so the scope check runs before the
operation does. 420 tests pass, up from 416.

Two things in this step are better than what was asked for. The
projected-record refusal is not one test but a classification: an
exhaustive `against_a_published_name` over all forty-seven
operations, with no default arm, so an operation that wrote a
projection would have to be classified as doing so before it would
compile. That turns decision 3 from a rule a reviewer has to
remember into one the compiler enforces. And the capability refusals
are built from credentials holding everything *except* the one
capability under test, then followed by a successful call on the
same connection -- so a refusal cannot pass by being a dead socket,
which is the way that kind of test usually rots.

`scripts/check-store-trait.sh` and `scripts/check-api-docs.sh` are
now `pre-commit` hooks, each with a `files:` pattern narrow enough
that it does not run on every commit, which makes them CI-enforced
because `ci.yml` runs `pre-commit run --all-files`. This session
checked that they fire rather than that they pass: deleting the
`create_zone` row from `docs/control-api.md` made `pre-commit run
api-docs` exit 1 naming the operation, and the page was restored
from a copy taken first. Finding them unwired was the survey's
twelfth finding and this closes it; `docs/development.md` had two
passages saying both scripts are run by hand, which are corrected
here.

The step found a contradiction in this plan's own decision 3, in the
paragraph this session had written while reviewing step 6b, and was
right to. The decision says a projected record will *never* have a
resource kind; the sentence describing what 6b did said 9 onward was
reserved "for projected records and content blobs", which reserves a
number for the thing that will never need one. The schema's comments
are narrowed to content blobs and the plan's sentence is corrected
to match, rather than the other way round: the normative claim is
the decision, not the description of what a previous step happened
to write.

`Diagnostics` takes fields 16 to 19 for the DNS counters, with 20 to
27 newly held for the other front-ends. Nothing populates them yet,
and each carries a comment saying it counts what a serving daemon
has answered -- so zero means nothing has been served rather than
nothing has gone wrong, which is the one way these differ from
`cross_network_answers`, whose zero is the alarm. `ARCHITECTURE.md`
is corrected again for the same reason as in 6b; its claim about
listening on no TCP port is the one sentence left for 6g.

**2026-11-29, AEDT. Step 6e: decision 2 holds -- a custom
`ZoneHandler` over the binding store works, and there is no cache in
this front-end.** The `teneral-dns` crate exists, 441 tests pass, up
from 420, and the phase's one real technical unknown is closed in
the affirmative. The trait is `#[async_trait] pub trait ZoneHandler:
Send + Sync` and with no features enabled it wants seven items.

Two things had to be done to satisfy it, and one is worth recording
because it will shape 6f and 6g. `origin()` returns a borrow, so the
handler owns a `LowerName`. And `#[async_trait]` boxes a future that
must be `Send`, while `ReadHandle` is `Send` and **not** `Sync`, so a
`&dyn ReadHandle` held across an await does not compile; the view is
passed as `&mut dyn ReadHandle` instead. Unique access is the right
shape for a view in any case. One compile error found it.

The feature set is **empty**. `default-features = false` and nothing
added, reached from nothing as decision 16 asked, with each feature
left off recorded against what would need it: `resolver` is 6f's
because it gates the forwarder, `metrics` stays off per decision 15,
and the DoT, DoH, QUIC and DNSSEC features are what keep TLS out.
Nineteen third-party crates are actually compiled for Linux, against
thirty-four lockfile entries added.

That gap is a finding against this phase's own definition of done,
and the item was wrong rather than the result.
`hickory-proto-0.26.4/Cargo.toml:99` carries `"ring?/std"` inside its
`std` feature -- a weak reference that enables ring's own `std` only
if something else has already enabled ring, which nothing has --
and cargo records a lockfile entry for the referenced optional
dependency anyway. So `ring` and `untrusted` are in `Cargo.lock`,
and `cargo tree --workspace -e normal` and every build's compile
lines contain neither. The management session verified both ends of
that before rewording item 5 from "appears in `Cargo.lock`" to "is
compiled". One consequence is in *Future work*: `cargo deny check
advisories` reads the lockfile rather than the build graph, so an
advisory against `ring` would one day fail the supply-chain lane
over a crate this project never compiles.

Decision 9 was also wrong, and the step said so plainly. The serial
is the greatest cursor among the zone row and its static records, so
deleting the newest record **lowers** it -- it is not "monotonic by
construction". Nothing compares serials here, so the defect is
latent rather than live, and it is in *Future work* with the two
fixes and what each costs. The decision itself stands.

Twenty-one tests, every one of them two networks publishing `lan`
and both holding `printer.lan` at different addresses, served on two
loopback sockets with a catalog each. They pin the flags word and
the section counts by reading the twelve-octet header by hand rather
than asking hickory's builder, which is what makes them evidence
about bytes. Among them: the TTL split from decision 13 proved in
one process on one name, a lapsed lease's name vanishing with
nothing swept, a zone deleted through the API ceasing to be
authoritative at once while the other network is untouched, and
three hostile query names denied rather than erroring.

One measured encoding fact is carried into decision 12 for 6h:
hickory writes an answer's owner name uncompressed, so a
`printer.lan` A reply is 56 octets where a compressing server's is
45. A length comparison against a dnsmasq capture will fail on that
alone, and compression is optional in RFC 1035 section 4.1.4, so it
is a divergence to assert rather than a defect to chase.

Ten judgements, all accepted. The two that a reader should know
about: `ANY` is answered as `A`, an address record being the only
type a name below the apex can hold; and there are no apex NS
records, so an NS query at the apex is NODATA -- the reference's
declared authoritative zone was measured emitting one, so this is a
divergence, and it is tolerable only because nothing here delegates
or transfers. `AGENTS.md` and `ARCHITECTURE.md` were corrected again
on 6b's precedent, which also retired a stale sentence claiming the
repository has no remote and that no CI lane has ever run; four
merged pull requests say otherwise.

**2026-11-30, AEDT. Step 6f: what is ours is answered, what is not
is forwarded, and what should not leave does not.** Migration 0012
adds `binding_by_address`, taking the schema to 12 and closing the
gap this session found while checking the step's premises: a
reservation can now answer its own address's reverse query.
`published_address` is the probe, and its shape is better than the
brief asked for. It does not restate the forward precedence; it
gathers candidate names by address in precedence order and puts each
back through `published_name`, keeping the first whose forward
answer actually contains the address. One rule, asked from two
sides, with a consequence worth having: a PTR can only ever name a
host whose own A record is that address at that instant, so the two
directions cannot disagree.

466 tests pass, up from 441. The `resolver` feature costs thirteen
compiled crates, and a clean build into a fresh target directory
printed 155 compile lines with **zero** for `ring`, `untrusted`,
`rustls`, `aws-lc`, `openssl` or `webpki` -- which this session
confirmed from its own build log, the lockfile entries for `ring`
and `untrusted` still being the weak-feature artefacts step 6e
diagnosed.

Two plan corrections came out of it, both because the step followed
a measurement over this plan's prose. EDE 14 does not ship:
`hickory-proto` has no extended-error variant, and the response's
EDNS is built inside hickory's own request handling where only NSID
can be inserted and a zone handler cannot reach. Both blockers were
verified in the crate source by this session rather than taken on
trust, and the decision now records it with the gap in *Future
work*. And a reverse denial carries `aa` with an **empty authority
and no SOA**, where decision 17 had implied the forward miss's SOA:
a reverse zone is derived from an interface's prefix, so it has no
row, no suffix, no TTL and no position to make a serial from, and an
SOA for it would be four invented facts. The measured row says
NXDOMAIN, `aa` set, empty authority. The wording changed, not the
code.

The isolation test is the one this phase exists for, and the step
checked that it has teeth rather than that it passes: two networks
whose stub upstreams answer `shared.example` differently, asked in
both orders, each getting its own answer -- and sharing one
forwarder behind both catalogs through a `OnceLock` made it fail
with the two addresses swapped. `catalog.rs` was restored from a
copy taken first.

Proving a query did not leave is done properly: every stub counts
the names it was asked, and `asked_nothing()` is the assertion, so a
hygiene rule cannot pass by the stub being unreachable. The single
label, seven private and link-local reverse addresses outside the
prefix, and an unheld address inside it are each answered locally
with nothing asked, while a public reverse query in the same test
*is* asked -- which is what makes the negative meaningful. The
`local=` equivalent needed no code, as decision 12 predicted, and is
asserted anyway.

Nine judgements accepted, three worth a reader's time. A reverse
zone can only be cut at an octet, so a prefix that is not
octet-aligned is answered under the enclosing zone and all of it
denied authoritatively rather than forwarded -- the conservative half
of the trade. The single-label guard is registered only where a
network forwards, while the private-reverse zones are registered
always, so that answer does not depend on whether an upstream
happens to be configured. And an operator's zone whose suffix is a
reverse name beats the derived one, which falls out of registration
order and is deterministic.

One pre-existing test broke and was repaired rather than patched:
`schema.rs`'s upgrade test composed its hand-written event states as
a build at schema 9 wrote them, which stopped being
`SCHEMA_VERSION - 1` once 0011 landed. Its states are now composed
as a build at 11 does, and its assertions say that this migration
rewrites no event state -- which is the thing that test exists to
check.

**2026-11-30, AEDT. Step 6g: the daemon serves DNS, and the first
TCP listener in this tree is open.** `--dns-interface` and
`--dns-port`, one `Server` per served network because a catalog is
per network and `Server::new` takes exactly one handler, UDP and TCP
both bound by our own code on the interface's own address and handed
over already bound. 499 tests pass, up from 466.

The interface-to-network judgement follows phase 5's shape rather
than reinventing it: `claimed_by()` returns `Claim::By(&str)` or
`Claim::Unclaimed`, and the approved network name exists only inside
the first variant, so a caller cannot build a catalog or a startup
line from a name the judgement did not approve. No boolean anywhere.
The startup line is asserted element by element out of a real
daemon's stderr, and the same test puts one query over TCP and reads
the `aa` bit out of the flags word.

The socket hand-off was chosen for the phase that comes after this
one, and the step said so: a namespace datapath changes only
`bind_udp` and `bind_tcp`, because a bare `bind` is a per-thread
syscall that `setns` can wrap, where an async bind inside the runtime
could not be.

**Correction, 2026-12-26.** The last sentence is wrong and was
load-bearing. The hand-off is the seam it was taken to be, but it is
not the whole change: `setns` moves a thread, and every read that
follows the calling thread's namespace rather than a socket's has to
be asked of a thread inside the right namespace. The address and
prefix an answer is derived from is one such read, `getifaddrs`
opening a netlink socket of its own for each call, so a namespace
costs a thread that stays to answer rather than two wrapped `bind`s.

All four diagnostics counters move, and the step checked them by
mutation rather than by reading them once -- dropping an increment
failed the test, and forcing the wrong-network predicate false made
the daemon report a cross-network answer. One honesty point came out
of that and is now in the schema and on the reference page: the DNS
wrong-network counter records a **detection** and not a refusal,
because hickory has already written the reply by the time it is
counted. That is weaker than the DHCP counter it is named after, and
tolerable only because decision 4's structure is the actual
prevention -- a catalog per network, picked by the socket -- with the
counter as the belt-and-braces reading that should never move.

The subscriber is sixty hand-written lines rather than
`tracing-subscriber`, on the grounds that a formatting, filtering and
span stack is a dependency `cargo deny` could not be given a reason
for when the whole requirement is one line on a failure. Accepted,
and the comment says it is deliberately minimal.

**This session added a provenance row the step should have.** Option
15 in an OFFER or an ACK is covered by the measured
`dns-domain-name-option-position`, but option 15 in an answer to an
INFORM is a *seventh* option where
`dhcp-inform-answered-without-a-lease` measured six, and it shipped
with the documentation calling it "teneral's own reading rather than a
measured one" and no row at all. `AGENTS.md` is explicit that a wire
behaviour with no row is not shipped, and that includes an ordering
that merely seems incidental. The row is now
`dhcp-inform-answered-with-the-derived-configuration`, cited to RFC
2131 section 4.3.5 -- which has a server answer an INFORM with the
client's configuration parameters and does not enumerate which, so
the set is the server's to choose -- and it states plainly that the
seventh option claims nothing about the reference, which was never
measured answering an INFORM with a domain configured. The
preamble's count of RFC-cited rows went from five to six with it.

One gap is real and is in *Future work*: a DNS socket that dies does
not stop the daemon, where a DHCP socket that dies does. A daemon
whose DNS server is dead keeps handing out leases naming itself as
the resolver, which is the configuration this phase exists to make
honest, broken again and quietly. hickory reports a dead socket only
to whoever awaits the server, so the fix is a task and a cancellation
handle per network -- which the namespace phase needs anyway. The
diagnostics counters are the field signal until then.

For 6i: `docs/api-design.md:985` says "no TCP port in the daemon"
inside a preserved quotation of the 2026-11-25 transport
recommendation. It is accurate about the control plane's own
listener and it is a historical record, so item 32's grep should
leave it alone rather than rewrite a quotation to match a later
fact.

**2026-11-30, AEDT. Step 6h: the lab found a defect that made the
whole phase not work, and that is the best argument for decision 1
this plan will ever have.** In `lbrlab-dns-1795946093`, teneral could
not serve both overlapping networks at all: both gateways hold
`10.0.0.1/24` in one namespace, so the second socket's bind failed
with `EADDRINUSE` and the daemon refused to start. Nothing in the
repository's own tests could have caught it -- the build container
has one interface -- and nothing in six steps of review did either.
The fix is `SO_BINDTODEVICE` before the bind, which the DHCP datapath
has done since phase 5 and which also settles the egress, two equally
specific routes covering the shared prefix. It was measured first as
uid 1000 with no capability at all on port 5353, isolating the kernel
behaviour from the privilege question, and then end to end on 53;
the row is `sock-same-address-port-needs-bindtodevice`, and decision
4 now says the thing it had left out.

With that fixed: one process, pid 4210, uid 1000, holding
`cap_net_bind_service` **and nothing else** -- no `CAP_NET_RAW`,
because DNS needs no packet socket, which is one capability less than
the DHCP front-end needs. `ss` shows `10.0.0.1%gw-n1:53` and
`10.0.0.1%gw-n2:53`, UDP and TCP. A client in each namespace asked
for the same name in the same zone suffix and got its own network's
address, in the client's own words. The counters partition exactly:
thirteen answered authoritatively plus one refused equals the
fourteen queries asked, with both cross-network counters at zero.

Seven cases, all `compared`, and the rig now holds twenty against
sixty-four rows with subjects for two protocols. Every rig answer
matched the real daemon's captured bytes exactly, which is an
independent check on the subject rather than on the comparison. The
protocol refusal was proved by copying a case and changing only its
protocol to `tftp`: it failed, naming the registered protocols. The
collision divergence is asserted in bytes and was mutation-checked
from both sides -- making teneral behave like the reference, by
ordering leases the other way, failed both halves and named every
field that stopped diverging.

Decision 14's measurement, taken on two vCPUs shared with the daemon
so every figure is a floor: a static record 5025 queries a second, a
binding's name 4018, a PTR 3334, an in-zone miss that walks the whole
precedence and builds an SOA 2113, and a forwarded answer out of the
resolver's cache 181943. The honest reading is that no cache is
needed -- five thousand a second is ample for a home or hypervisor
network -- but the thirty-six-fold gap says plainly that the store
read is the cost, so decision 2's cache is the right lever if anyone
ever serves tens of thousands, and the in-zone-miss figure is the one
to watch.

**One divergence this session reclassified.** The step declared the
recursion-available bit a deliberate improvement: the reference sets
`ra` on every answer, teneral only on a forwarded one, which the case
called "the more informative bit". That is wrong. RFC 1035 section
4.1.1 defines `ra` as denoting whether recursive query support is
available *in the name server*, which is a property of the server and
not of the answer being returned, so a network with upstreams
configured clearing the bit tells a client something untrue -- and a
stub resolver entitled to believe it could stop asking teneral for
any name outside the zone. The case now records it as a defect, the
field stays in the divergent list so that the day it becomes
settable the case fails and says so, and *Future work* carries it
beside the Extended DNS Error, because both are blocked on the same
thing: hickory builds the response header and its EDNS inside its own
request handling, where a zone handler cannot reach. One piece of
work closes both.

The lab is torn down and confirmed gone, and the twenty-nine packet
captures were copied off it first -- experiment 7's are cited by the
corpus and would have died with the instance, which is the mistake
phase 5 made with the lab itself.

**2026-11-30, AEDT. Step 6i: the documentation, and what it found
still wrong.** `docs/dns.md` exists and is written for somebody with
no plan in hand, including the parts that are not flattering: the
serial's flaw, the lifetime split being teneral's own with no
measurement behind it, and a table of twelve limits ending at the
recursion-available bit and the socket that can die unnoticed. The
step ran at opus rather than the sonnet this row specified, which was
this session's call: the page is the one a reader will use instead of
the plan, and the fold-back is judgement rather than transcription.

It found `docs/development.md` describing a repository that no longer
exists -- four crates, no remote, no CI lane ever run, a review bot
that could not run and no file reviewed -- when there are five
crates, four merged pull requests, two bot pushes and twelve of a
hundred and sixty-two files marked reviewed. That page is the one a
newcomer reads first, and it had been stale since phase 2 wrote it
against a repository that had not been created yet. Corrected against
what the tree proves, with the exported configuration snapshot named
as the record and the two rows it contradicts flagged rather than
guessed at.

It also found plan citations in shipped code and documentation, which
`PUSH-AUDIT.md` has a check for. The ones this phase wrote -- in
`teneral/src/dns.rs`, three corpus cases and `docs/differential-rig.md`
-- it fixed. Three more it reported rather than touched, correctly,
because they predate the phase: this session confirmed with
`git log -L` that two came from phase 5's `172cc45` and one from
phase 4's `a0ed536`, then fixed them anyway, on the grounds that
three comment lines in files this phase had already rewritten are
cheaper to correct now than to carry to the push audit as an issue.
A sweep over every crate finds none left.

Three *Future work* entries this plan's own 6i row had asked for were
missing, and the step wrote them: the per-network footprint, the
store-read-per-query figures with what they imply, and the
client-name questions that remain open. Two entries were closed --
the one saying nobody had measured the reference's DNS side, which
this phase did, and the `dhcproto` subtree note asking what hickory
would eventually cost, which is now two crates rather than the
fifty-four it feared -- and the multi-interface-namespace entry was
amended rather than closed, because the lab answered its send side
and left the DHCP receive side open.

`AGENTS.md` gained two conventions and nothing else: that a test
touching names uses two networks publishing the same suffix *and* the
same name, which is this project's central property on the axis names
travel on, and that a projected record is never a row. `README.md`'s
claim that nothing speaks DNS is gone, with one curated link.
`ARCHITECTURE.md` needed only a link, every earlier step having
corrected it as it went.

**2026-11-30, AEDT. The definition of done, as run.** All
thirty-five items were run rather than ticked. Thirty-three passed.

One **failed as written and the item was wrong**: item 6 said the
schema version is 11, and it is 12. The third migration is the index
that lets a binding be found by its address, which arrived when
decision 17 was extended after step 6e and which this item was never
updated for. Corrected where it was stated.

One passed **with a qualification worth stating rather than
hiding**: item 25 asks that `teneral serve` with neither interface
flag behave exactly as before, proved by phase 4's and phase 5's own
daemon tests passing unchanged. Those tests do pass, and one of them
was edited -- the assertion that the help text names the one flag
with no default now loops over two. It still asserts the DHCP flag,
so nothing was weakened, but "unchanged" is not literally true and
the item should not be read as though it were.

The lab items, 27 and 28, were verified from the evidence recorded at
the time rather than re-run, because step 6h tore the lab down as it
was told to: the two clients' own `dig` output and the five counter
readings are in the execution notes above and in the lab
repository's experiment 8. Re-running them means another deployment,
which is phase 8's business.

What the numbers came to: 499 tests, twenty differential cases
across two protocols, sixty-four provenance rows of which six are
RFC-cited, schema 12, and nothing cryptographic compiled. The three
plan citations in code that predated this phase were removed, so a
sweep over every crate now finds none.
