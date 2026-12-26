# The binding store

The binding store is the layer everything else in teneral is a
projection of. It holds the networks the daemon serves, the
interfaces attached to them, the address ranges they own, the
answers an operator configured for a client identity, the leases
that record who is actually using which address right now, and the
names each network publishes -- the suffixes it is authoritative
for, the records an operator wrote into them, the resolvers it
forwards everything else to and the names it sends there instead of
answering them -- and the DHCP option values it answers with beyond
what its interface says. Every front-end is a translation
between a wire protocol and a question asked of this store, and no
front-end holds per-network state of its own.

It is a crate, `teneral-store`, rather than a module of the
daemon. Its surface is an interface other things link, and one of
its rules is only mechanical across a crate boundary: every
operation takes the network it applies to, and a caller that
wanted to skip the network would have to add a public method to
do it, which is a diff a reviewer sees. Nothing in the crate
hands out a database connection and no SQL leaves it.

There is one implementation, SQLite behind a trait. SQLite is
chosen for what it is good at here: one process, one file, real
transactions, and a read snapshot that costs nothing. The trait
exists because a second backend is foreseeable, and it is written
against what the control plane asks of a store rather than
against what this engine happens to offer -- the five demands
below are that specification, and each method group says which
of them it serves. What would make a second backend necessary is
a measured figure rather than a judgement, and [What the store
costs](#what-the-store-costs-and-when-sqlite-stops-being-the-answer)
is that figure.

## Contents

- [The shape of the interface](#the-shape-of-the-interface)
- [The five demands](#the-five-demands)
- [The schema](#the-schema)
- [Client identity and selector precedence](#client-identity-and-selector-precedence)
- [Which name a network answers with](#which-name-a-network-answers-with)
- [The lease lifecycle](#the-lease-lifecycle)
- [Tokens and write attribution](#tokens-and-write-attribution)
- [The event log, the cursor and the epoch](#the-event-log-the-cursor-and-the-epoch)
- [Retention](#retention)
- [The diagnostics](#the-diagnostics)
- [Migrations and the pragmas](#migrations-and-the-pragmas)
- [What the store costs, and when SQLite stops being the
  answer](#what-the-store-costs-and-when-sqlite-stops-being-the-answer)

## The shape of the interface

Two traits over the resources, and a third over the credentials.
`BindingStore` is the store: everything that changes it, plus the
handful of reads that cannot be answered from inside one network.
`ReadHandle` is a view of the store frozen at one position in its
history, and is where every network-scoped read lives. A store and
a consistent view of one are different things with different
lifetimes, which is why they are different types. `TokenStore` is
the third, and [Tokens and write
attribution](#tokens-and-write-attribution) says why it is not part
of the first.

Both are asynchronous, and that is a design rather than an
annotation. SQLite is a synchronous library; a read transaction
borrows its connection, and a connection may be moved between
threads but not shared, so a transaction cannot be held across an
`await` in any future a multi-threaded executor will accept. A
held, consistent view is exactly what the second demand asks for.
The two cannot both be true inside the caller's task, so the
transaction lives somewhere that is not a future:

- **One writer thread** owns the write connection and is fed by a
  channel. A write is a message and its reply carries the cursor
  the write was assigned. One writer is what makes the sequence
  numbers a total order rather than an interleaving that looks
  like one, and it is what puts every commit's `fsync` on a
  thread the store owns.
- **One thread per live view**, each holding its read transaction
  on its own stack for as long as the view is held. The
  write-ahead log makes concurrent readers free, so they contend
  neither with the writer nor with each other. A view is an
  asynchronous object whose methods are channel round trips, and
  dropping it ends the transaction and the thread.

The threads are the store's own rather than a runtime's shared
blocking pool. A shared pool is shared with every other blocking
call in the process, so a writer in it can be crowded out by work
that has nothing to do with this store -- and the failure that
produces is one network's request waiting on another network's
`fsync`, which no single-network test can see. It also keeps the
choice of runtime with the binary: the only runtime machinery the
crate uses is a channel.

Two consequences are worth knowing before building on it.

A caller never wraps a store call in `tokio::task::spawn_blocking`.
There is nothing left for such a helper to move, and the crate
could not make that call itself even by mistake: it depends on
tokio for channels alone, and `spawn_blocking` does not exist
without a runtime feature.

And a view costs a thread while it lives, so it is something to
open, use and drop rather than to keep by. `live_views` reports how
many are live, which is the quantity a bound on them is enforced
against. It is on the trait rather than on the implementation,
because the bound belongs to the layer above and a server holding a
`dyn BindingStore` has to be able to read the number it is
bounding. It counts every view the store has handed out, whatever
opened it, so a bound enforced on one layer's own count and
reported against this one is the arrangement that notices the day
the two disagree.

## The five demands

The control plane's design makes five numbered demands of a
storage layer; see
[api-design.md](api-design.md#what-this-asks-of-the-storage-layer)
for them in their own words. They are what the traits' shape comes
from, and each method group's documentation names the ones it
serves, so that a second implementation can tell a shape that was
chosen from one that merely happened.

**1. A total order over mutations, assigned by the store.** Every
mutating method returns the cursor it was assigned, never a bare
success. A cursor is not something a layer above can invent on top
of a CRUD interface: with more than one writer there is no
consistent order to invent. Each write also appends an event
describing its result, in the same transaction as the write
itself, so a write that could not name its cursor would be a write
that had emitted no event -- and a store whose history silently
misses a change is worse than one that refused the change
outright.

**2. Reads consistent with a point in that order.** `read()` hands
back a `ReadHandle`, which reports the cursor it reads at and
answers every question from that one position for as long as it is
held. Independent getters that agree most of the time are the
worst possible property: a consumer assembling a snapshot from
them would see a network's ranges as they were before a change and
its attachments as they were after, with nothing in the result
saying so.

**3. Compare-and-set on identity.** The methods that change or
remove an existing resource take the cursor the caller read it at
and refuse if the resource has moved on. The two operations the
specification names by hand are each one method, not a pair:
`create_binding` refuses an address a lease holds, and
`create_binding_revoking_lease` takes the lease and writes the
binding in one transaction, so there is no state in which an
address was taken from a client and the binding that justified
taking it was not written. Two methods compare an identity rather
than a position, because that is the token their caller has:
`renew_lease` compares the client, a renewal arriving from the
wire with no position to present, and
`create_binding_revoking_lease` compares the lease id.

**4. The network is a parameter of every method.** Not a column an
implementation is trusted to filter on. A method that takes an
address and whose implementation happens to scope by network is
the shape that breaks, and it passes every single-network test.
The exceptions are enumerated in each trait's own documentation so
that a reader can tell a deliberate one from an oversight, and
they are all of one kind: a question with no network to be asked
within. `epoch` and `schema_version` describe the file, and
`mint_epoch` replaces the half of every cursor that qualifies every
network's positions at once; `cross_network_answers` counts a
disagreement between two networks, so attributing it to one of them
would hide which pair it was; `read` is scoped by a position rather
than by a network, and `live_views` counts those views;
`subscribe` reports where the one order has reached, and that order
spans every network; `identity` answers for the file, like the two
above it; `networks` answers with the set of networks;
`history_everywhere` is a scope a watch may legitimately ask for;
and `interface_owner` and `explain` both *answer* with a network,
being the resolution step a datapath performs before anything is
scoped. Note that the last two are the opposite of the shape the
demand warns against: they take no network and return the one
they found, so a caller cannot ask about one network and be handed
another's answer.

`interface_owner` is on both traits, and the two are not
duplicates. The one on the store is the datapath's: it asks which
network an interface belongs to for every packet it answers, and it
needs that cheaply and with no position attached, where opening a
view would cost a thread per packet. The one on a read handle
answers the same question *as of a position*, for a caller that is
reading other things at the same one and needs the answers to agree
with each other -- a resolution and a read of the resource it
resolved to, taken from two separate reads, could describe two
states that were never true together. Each method's documentation
points at the other, so that neither is removed later as a
duplicate of the other.

**5. History retention belongs to the store.** The event window is
durable and is truncated durably. The bound is applied inside the
write that triggered it and the low-water mark it moves is a row
in the database, not a counter in memory. A ring buffer in the
layer above would lose its history at every restart and so turn
every restart into a resync for every consumer, which is the
resume path wasted entirely.

## The schema

Fourteen tables. Every one is `STRICT`, so a value whose type does
not match its column is refused rather than stored as given --
without it a column declared `INTEGER` holds the text `10.0.0.5`
quite happily, and every comparison against it then answers
something other than what the query meant.

An IPv4 address is one `INTEGER` holding its 32-bit value, never a
dotted quad in `TEXT`. "The lowest free address in this range" is
then ordinary SQL and range containment is a comparison; as text
both are string operations that give the right answer for a /24 and
the wrong one the first time a range crosses an octet. Every
address column carries `CHECK` constraints bounding it to the
unsigned 32-bit space, SQLite's integers being signed and 64-bit.
IPv6 is not in this schema at all, and the column is deliberately
not widened in advance: the migration that adds v6 is where the
choice between a 16-byte blob and a table of its own gets made,
with something actually using it.

There is one exception and it is worth knowing which: a static
record's data is `TEXT`, holding the record's presentation form. The
reason the rule exists does not apply to it, because the two
questions that make a dotted quad wrong -- the lowest free address
in a span, and whether a span contains an address -- are never asked
of a record's data. What *is* asked is equality, which is why the
data is part of the record's key, and the column has to be able to
hold whatever the next record type's data turns out to be -- which it
has already had to do twice. What keeps the equality sound is that the
text is canonical: the data is parsed according to the record's type
on the way in and written back as the one rendering of it, so
`10.0.0.5` cannot become two rows, an alias is held lower case and
without a trailing dot, and a text record's character-strings are held
as one quoted line.

Every configured row carries a `cursor_seq`, the sequence number of
the event the write that produced its state emitted. A reader gets
the position each row was last written at without a second query,
and a caller that wants to change a row presents that position
back.

Every resource row also carries a `written_by`, and every event a
matching `actor`. Both are written in the same statement as the row
and the event they describe, because a write whose attribution can
fail separately is a write whose attribution is sometimes absent.

| Table | Key | Why that is the identity |
|-------|-----|--------------------------|
| `store_identity` | the single row | The epoch: the half of a cursor that says whose sequence numbers these are, with the actor that last minted it and when. |
| `event_log` | `seq`, autoincrementing | One row per mutation, in the order the store applied them. |
| `event_history` | the single row | How far the log has been truncated. |
| `network` | `name` | The caller's own name for the network, opaque to the store. |
| `attachment` | `(namespace, ifname)` | An interface belongs to exactly one network, and the key is what refuses the second claim. |
| `address_range` | `(network, name)` | A span of addresses a network may allocate from, named within it. |
| `binding` | `(network, selector kind, selector value)` | A selector means nothing outside a network, so it is not a resource of its own. |
| `lease` | `(network, address)` | Within one network an address has at most one holder; a client may hold two addresses. |
| `zone` | `(network, suffix)` | A suffix one network is authoritative for. Two networks publishing one suffix is the ordinary case, so the suffix alone is not an identity. |
| `static_record` | `(network, name, type, rdata)` | The whole of a record is its identity, because one name legitimately holds several records. |
| `upstream_resolver` | `(network, address)` | Somewhere one network forwards to. A network with no rows here does not forward. |
| `dhcp_option` | `(network, code)` | One network answers one value for one code, so the value is the only thing about a row that can change. The same code in two networks is the ordinary case. |
| `forward_name` | `(network, name, address)` | A name a network sends to a resolver instead of answering it. One name sent to two resolvers is two rows. |
| `token` | `id` | A credential is store-global: its answer is which networks may be reached, so it is not keyed by one. |
| `token_network` | `(token, network)` | The networks one token may reach, as names rather than references -- a token may be minted before its network exists. |
| `token_capability` | `(token, capability)` | Rows rather than columns or bits, so a capability for a resource this schema does not hold yet is an insert. |

**A network is a name, one number and one switch.** The name is the caller's,
unique in the store, and opaque here: a UUID and the word `guest`
are equally valid, because a consumer that already has a stable
identifier for the thing should not have to keep a mapping to a
second one this store invented. It is deliberately not keyed on the
subnet, which two networks may legitimately share, nor on an
interface, which can be renamed. A network holds no addresses of
its own and owns zero or more ranges as child rows, which is what
makes a static-only network with no range and a home network with a
pool the same resource with different children rather than two
modes.

The number is how long, in seconds, an address the network gives
out is held for, and it is the only *value* a network configures
because it is the only one a protocol answer carries that cannot
be observed. A front-end takes the address and the mask from the
interface a request arrived on, afresh for each request and
remembering neither, which is observation rather than state. How
long a client may keep an address is a decision somebody made, and
a front-end that held one would be holding per-network state of its
own. Every network has one: a network nobody has configured reads
as twelve hours, including every network written before the column
existed, because a network that has not chosen is not a network
answering a little less -- it is one no client can be answered from
at all.

The switch is `accept_client_names`: whether this network takes the
name a DHCP client asks to be known by. It is **off** unless an
operator turns it on, including for every network written before the
column existed, and the default is the safety argument rather than
caution. That name arrives in an unauthenticated packet, so a network
that accepts one has accepted a write into its own name space from
whoever is on the link; a deployment that writes the name it wants
into a binding wants that never to happen, and a home network wants it
always. One process serves both, so it is a per-network value rather
than a property of the daemon. It governs both halves: where it is off
a lease carries no name whatever the client sent, and a name stored
while it was on stops being answered with, because which name a
network answers with is decided when a name is read.

**An attachment's primary key is `(namespace, ifname)`, with the
network an ordinary column**, and that is the most important line
in the schema. An interface belongs to exactly one network, and a
second network's claim on an already-attached interface is the one
place where a cross-network leak would be *configured* rather than
coded -- so the database refuses it, whether or not any code above
remembered to look. Keyed the other way round, as
`(network, namespace, ifname)`, both rows would be accepted and
every single-network test would still pass. Note that the network
is still part of how an attachment is *addressed*; the uniqueness
key is deliberately narrower than the address. The namespace is in
the key because an interface name is unique only within a network
namespace, and both of the namespace-using consumers put each
network in one of its own.

**A range is identified within its network**, and ranges in one
network may not overlap each other: two ranges that both contain an
address make "the lowest free address" a question with two answers.
Identical spans in *different* networks are not a conflict and
routinely occur, which is the case the whole store exists to get
right.

**A binding's identity has three parts because a selector is not a
resource.** A selector is a `(kind, value)` pair meaningful only
inside a network -- the same hardware address in two networks is two
unrelated clients, legitimately -- so there is no table in which a
selector exists on its own, no row to reach without naming a
network, and no identifier the store could hand out that would let
somebody try. The address is *not* required to fall inside one of
its network's ranges: a network with no range at all is a supported
and common configuration, and a reservation outside a pool is how
an operator keeps an address the pool can never hand out. Nor is
the address unique within a network, because two selectors for one
machine -- its MAC and its client identifier -- legitimately point
at one address and the store cannot tell that case from two
machines colliding.

**A lease is keyed by `(network, address)` and not by the client.**
Within one network an address has at most one holder at a time,
which makes it a true key; a client may legitimately hold two
addresses while it moves from one to the other, which makes the
client not one. The consequence is that "what does this client
hold" is a query rather than a key lookup, and it is a first-class
operation rather than a filter a caller applies to a list of
everything -- that question being the one the existing consumer
cannot ask at all today.

A lease also carries a nullable `hostname`: the name its client asked
to be called, stored where its network accepts client names. It is one
label and never a whole name -- the zone's suffix is appended by
whatever publishes it -- and it is what the client *asked for* rather
than a statement that the network answers with it. See [Which name a
network answers with](#which-name-a-network-answers-with). It is on the
lease because the lease is the only row there is: a client is not a
resource here, and a client that moves to a second address names itself
again on the way.

**A zone is a suffix and a TTL, and everything else an answer
carries is derived.** The suffix is the zone's identity inside its
network and nothing outside one: two networks publishing the same
suffix is the ordinary case, so there is no row to reach without
naming a network. That is the second axis of the property this store
exists to get right. Two networks may share an address, and from the
moment the store holds names they may share a *name* -- `printer.lan`
in a home network and `printer.lan` in a tenant network are two
unrelated machines -- and an answer out of the wrong network's zone
is worse than a wrong address, because a wrong address is noticed in
minutes while a name that resolves to somebody else's host is a
working connection to the wrong machine.

The TTL is how long a resolver may cache a record the zone
publishes, and it is the only other column because everything else
is derived: the SOA's names from the suffix, its serial from the
position of the most recent change affecting the zone, its timers
from fixed values. Nothing consumes a refresh or a retry here --
there is no secondary and zone transfer is refused -- so those are
fields of a record that has to be well formed rather than parameters
anybody tunes, and a column nobody reads is one that can be wrong
without anybody noticing. Zero is a legal TTL and not a sentinel for
"unset": it is the honest answer for a record that may stop being
true between one query and the next. The upper bound is the wire's,
because a TTL above 2^31-1 is one every resolver reads as zero.

One network may publish two zones, and one of them may be inside the
other -- `lan` and `guest.lan` together. A longer suffix is a more
specific statement about a narrower set of names rather than a
contradiction, so that is permitted, and the listing comes back
longest first so that the first zone a name ends in is the most
specific one by construction. What is refused is the same suffix
twice in one network.

**A name is held in the form a lookup compares.** A DNS name is
case-insensitive and a query arrives in whatever case the client sent
it, while a `TEXT` column is not, so a suffix and a record name are
lowered on the way in and the root's trailing dot is removed: `LAN.`
and `lan` are one zone, and two rows for it would be two
configurations of one thing with nothing saying which a query would
match. A name the wire format could not carry -- an empty label, a
label over 63 octets, a name over 255 octets once each label's length
byte is counted -- is refused where it arrives rather than stored and
discovered by whatever tried to answer from it.

A zone's suffix is held to eleven octets less than that, because a
zone is not only a name: the front-end derives `hostmaster.<suffix>`
for the SOA's mail box and `ns.<suffix>` for the apex NS, and a
derived name over the limit cannot be built at all. A suffix inside
the limit on its own and outside it once prefixed would be a zone the
API accepted and the front-end then refused to serve -- an interface
that stops being served, discovered at the next catalog build rather
than by the operator who wrote it. Eleven is what `hostmaster` costs,
one length octet and ten for the label, and the front-end has a test
that holds every name it derives to that number so a longer one
cannot be added without widening the bound here.

The accepted character set is narrower than the wire format's, and
there are two of them rather than one. A name that will be published
as a host's own -- a binding's, a lease's, the one a client asks for
in option 12, a zone's suffix, a name in a domain search list -- is
letters, digits and hyphens with no leading or trailing hyphen, which
is RFC 1123 section 2.1's rule about a host name. A record's owner
name and an alias's target may also hold an underscore, in any label,
because RFC 2181 section 11 says plainly that the letter-digit-hyphen
rule restricts host names rather than names, and `_acme-challenge` is
a real record name. The split is two functions rather than one with a
mode, so that a caller picks a rule by naming it.

The writes refuse such a name and the **reads answer with nothing
held**, and the asymmetry is deliberate. A query name is chosen by
whoever sent the packet, so a store that returned an error for one
would let an unauthenticated byte on the wire reach an error path.

**The whole of a static record is its identity**, which is what the
API's resource model specifies and is why the record's data is in its
key: one name legitimately holds several records, and a key without
the data would make the second of two configured answers overwrite the
first. The consequence is that there is no way to *change* a static
record -- a record whose data moved is a different record -- and
nothing is lost by the absence, because removing one row and writing
another says exactly what a consumer applying the events has to be
told in any case. The record's type is constrained to the types a
query can be answered from -- the address record, the alias and the
text record -- for the reason a selector kind is constrained: a type
nothing answers would be a record an operator configured, that the
store stored, and that no query would ever reach.

A record's name is the whole owner name rather than a label relative
to a zone, and which zone it belongs to is derived from it rather
than recorded. Two rules follow, and neither is expressible as a
constraint on one row, so both are checked in the transaction that
writes: a record whose name falls inside none of its network's zones
is refused, and a zone with records still inside it refuses to be
removed, naming one of them. A third follows from both: a zone cannot
be created at a name the network already holds an alias at, because an
apex answers that zone's SOA and its NS and RFC 1034 section 3.6.2
allows an alias to share a name with neither -- which the record write
path refuses at a suffix that exists already, so the zone write path
has to refuse the same pair arriving in the other order.

**Forwarding is opt-in per network, by configuring resolvers on it.**
There is no configuration file, so an upstream resolver is store
state, and it is per network because two networks legitimately want
different ones -- a home network's uplink resolver and a tenant
network's nothing at all. A network with no resolvers does not
forward, and the absence of those rows is the whole of that
configuration: a flag beside the collection would be a second place
for one fact to be wrong, and the alternative default -- inheriting
whatever the host resolves with -- would make every network a
resolver for whatever the host can reach, configured by nobody. A
resolver is reached on the protocol's own port and the rows are read
in address order, neither a port nor a preference being something any
consumer has asked for.

**A network's DHCP option values are rows keyed by network and code,
and not a column per option.** An option is a code with a value, which
is the shape both configuration grammars this replaces already have; a
store that modelled it as a column would have to migrate to learn the
next code. Seven codes can be configured -- 3, 4, 6, 42, 44, 119 and
121 -- and the column's constraint duplicates the list that exists in
the code, as a selector kind's does, because a code the front-end
cannot write would be a value an operator configured and no client was
ever given. The value is text holding one canonical rendering, parsed
by its code on the way in and refused, naming the code, where it could
not be encoded or would occupy more than 255 octets; the layer above
reads it back as a typed value, so the grammar is written once. A row
for code 3 or 6 replaces the value the front-end derives from the
interface, and no row leaves it alone, so the absence of a row is a
configuration and not a special case. [The DHCPv4 front-end
page](dhcpv4.md#configuring-an-option-value) describes the values.

There is one write for a value and not two. `set_dhcp_option` takes the
position the value is expected to be at: nothing is a compare-and-set
against the code not being configured, and a position is one against
the value still being where it was read. That keeps the rule that no
change to an existing resource is unconditional, and avoids the window
a remove-and-write would leave, in which a network answered the derived
router where an operator had configured another. The trait offers the
whole collection for a network, which is the only question a front-end
asks and is read once per reply, and **a single-row read**,
`dhcp_option(network, code)`, which no front-end uses: what asks is an
operator reading back the value they are about to change, which is
where the position a change is made against comes from. `None` there is
an answer -- the code is as the front-end derives it -- and not an
absence of one.

**A forwarded name is its own table and not a nullable name on the
upstream resolvers.** A resolver is where a network sends everything it
is not authoritative for; a forwarded name is a named exception that
beats a zone's authority. Folding them together would make "the
resolvers this network forwards to" a query with an `IS NULL` in it,
which is how a default becomes a special case of an exception. The
address is in the key because one name sent to two resolvers is two
places to ask, and there is no port column for the reason the resolver
table has none. The name is a whole owner name in a record's grammar,
since `_acme-challenge.<zone>` is the shape the table exists for.

The write refuses four names, all checked in the transaction: a name
inside none of the network's zones; a name that is one of the zones'
own suffixes, which would cover the zone entire and leave every record
in it unanswerable; a name a record of this network already stands at
or beneath, which the forwarder would be reached in front of; and a
name a zone of this network is published at or beneath, which would
take that subtree back from the forwarder and leave the row naming a
resolver nothing goes to.

**Every one of them has a mirror on the other row's own write path**,
because otherwise the same pair of rows is reachable by writing them
in the other order and the refusal protects nothing. The zone write
refuses a suffix a forwarded name covers; the record write refuses a
name a forwarded name covers; and those two read the one statement
that answers "which forwarded name of this network covers this name",
so the two write paths cannot come to differ about what covering
means. **The zone removal refuses a zone with a record or a forwarded
name inside it that no deeper zone still covers**, naming the row: a
row excepted from no zone's authority is one the write path refuses
outright, and a removal that left one behind would keep sending a name
to a resolver chosen for a zone the network has stopped publishing. No
deeper zone is what makes that the right question rather than any
suffix match, because zones nest -- a row an inner zone still answers
is a row the removal does nothing to, and refusing on it would make an
operator dismantle the inner zone to retire the outer one.

With all of that a forwarded name is strictly deeper than every zone
this network publishes and has nothing of the network's beneath it,
whatever order an operator writes in and whatever they remove. A zone
published *above* a forwarded name is accepted and has to be: that is
where an exception lives, and the row stays the deepest entry and goes
on being reached first. Which row covers a query is
the front-end's routing and not the store's: the list is in key order
and is not a precedence. As with the collection above, `forward_name`
reads one row by its whole identity, for an operator about to remove
it; a front-end reads the collection once, when a catalog is built.

Every child table references its network with `ON DELETE RESTRICT`. A
network with interfaces attached, ranges configured, bindings written,
leases held, zones published, records in them, resolvers or forwarded
names configured or option values set refuses to be deleted, and the
refusal names what is in the way: deleting a network and silently
detaching its interfaces would hand those interfaces to whichever
network claimed them next, and dropping a zone with its network would
take a whole name space with it with the first symptom being a client
resolving nothing. A lease is deliberately not a child of a range,
because a pool can be resized under a lease that is already held, and
cascading that into a revocation would take an address away from a
client still using it.

Every index over a network's own rows leads with the network. An
index on an address or a holder alone would answer a question
nothing should be asking -- which networks hold this MAC -- and a
lookup that can be answered without naming a network is the shape
that serves one network's answer to another. The reverse-lookup
index over the records is where that alternative is most tempting
and most dangerous: an index on the record's type and data alone
would answer a reverse query without naming a network at all, and
because two networks legitimately hold the same address what it
would answer with is whichever row the engine reached first. That is
this schema's signature leak arriving as an index rather than as a
line of code, and every single-network test would pass. The index
over a binding's address, which the same reverse lookup needs because
a binding is keyed by its selector and cannot be reached by address
otherwise, leads with the network for exactly the same reason.

There is exactly one index that does not, and it is worth knowing
which so that it is not mistaken for an oversight:
`event_log_by_time`, on the recorded time and the sequence, which
serves the age half of the retention bound. That bound is
store-global by construction, because the event log is one order
over every network together and truncating it is a single floor
rather than a floor per network. An index leading with the network
could not answer "what is older than this" without visiting every
network in turn. Nothing routes a read of a network's data through
it: it exists for the sweep of the log itself, which is the one
operation in the store that is legitimately not scoped to a
network.

## Client identity and selector precedence

A client presents several attributes at once: a hardware address,
perhaps a client identifier it was configured with, perhaps a DUID
and IAID, perhaps a user class or a vendor class. Each is a
selector kind, an operator may configure a binding against any of
them, and several of a client's attributes may have bindings in the
same network -- so an order between them has to exist.

Highest first: the client identifier, then the DUID and IAID, then
the hardware address, then the user class, then the vendor class.
One principle generates it. An attribute naming a single client
outranks one naming a class of clients; among the individual ones
the identity the client asserts outranks the identity of the
hardware it happens to be in; among the class ones the class the
deployment set outranks the class the vendor shipped.

The top pair of that order is not teneral's choice. RFC 2131
section 4.2 is normative: where a client supplies a client
identifier the server MUST use that identifier to identify the
client, and the contents of `chaddr` are the MUST-use fallback only
where no client identifier was supplied. That rule has a row in
[provenance.md](provenance.md) (`selector-client-id-over-chaddr`).
The rest of the order -- where DUID/IAID sits, the user class
against the vendor class, and the override semantics that make this
a precedence at all rather than a list of rules applied in turn --
is genuinely this project's own, is argued in
[api-design.md](api-design.md), and gets no provenance row, because
a row citing nothing would make that file's rule meaningless.

Because part of the order is invented, every lookup returns **which
selector matched**. That is not a nicety: a consumer has no way to
check that its understanding of an invented precedence agrees with
the daemon's except by being told which rule was applied. An
operator who configured a reservation against a hardware address and
is told a vendor class matched has found a precedence problem before
a user does.

## Which name a network answers with

Three things can supply one name, and the store settles between them
in this order:

1. a **static record** an operator wrote into one of the network's
   zones;
2. a **binding's** hostname;
3. the name a **client** asked for, on the live lease that got there
   first.

The loser of a collision gets **no name at all** -- no `-2` suffix, no
truncation -- because a client that silently became `laptop-2` is a
worse outcome than a client with no name, and because inventing a name
is inventing a fact about a machine. Between two leases the incumbent
keeps the name, which is this project's one deliberate divergence from
the reference implementation's measured behaviour; the argument is in
[dhcpv4.md](dhcpv4.md) and the row is
`dns-client-name-collision-dispossesses-the-incumbent`.

**The order is applied where a name is read, and nowhere else.** That
is the load-bearing part of this design rather than an implementation
detail. Applied when a name was written, the store would have to refuse
a lease's name that a binding later claimed, a binding configured after
a lease had taken the name could not take it back without something
walking the lease table, and the loser's name would be gone from its
row -- so a holder going away would not give the name back to anybody.
Applied on the read, every change of mind takes effect at the next
query with nothing swept and nothing restarted: a binding written or
removed, a record written, an incumbent's lease lapsing, the network's
switch turned off.

Three reads ask it, and they are the same rule asked three ways:

- `client_name_holder(network, label)` answers who holds a one-label
  client name. The DHCPv4 front-end asks it to decide whether to echo
  a client's name back in an acknowledgement: a client is told it holds
  a name only where the answer is its own lease.
- `published_name(network, name)` answers what the network answers for
  a whole owner name -- the addresses, and which of the three sources
  they came from, so that a caller building a reply can give a record
  derived from a lease a different lifetime from one an operator
  configured without asking a second question.
- `published_address(network, address)` answers what a network calls an
  address, and it is `published_name` asked from the other side rather
  than a second rule. The three sources are reached by address -- a
  record by the index over its data, a binding by the index over its
  address, a lease by its own primary key -- and each name they offer
  is then put to `published_name` and kept only if the forward answer
  carries the address back.

  So the precedence is not written twice, and the property that follows
  is the one a reverse answer most needs: the name a reverse lookup
  gives out is a name whose own address record is that address, at that
  instant. A reverse rule of its own could answer with a name the
  forward rule gives to another machine, which is a wrong answer in the
  direction people put into access-control lists. It hands back the
  forward answer, so the origin comes with it and a reverse record
  derived from a lease takes the same lifetime as the forward one
  without a second question.

  Where several names answer with one address the precedence decides,
  and within one source the store's own order does. Where one label is
  published under more than one of a network's zones -- `lan` and
  `guest.lan` together -- each of those names is a true forward answer,
  and the reverse gives the most specific one, which is the order the
  zone routing itself uses.

Each answers at the position of the view it was taken through, like
every other read here. A name that is not a name, or one outside every
zone of the network, is answered with nothing held rather than refused,
which is the asymmetry the schema section above describes: these are
the reads a query from the wire reaches.

Three details follow from the shapes involved. A static record is
matched by its whole owner name, so a record may be deeper in a zone
than one label; a binding's or a client's name is one label and is
answered under every zone the network publishes, because choosing one
of two suffixes would answer differently depending on row order. An
operator's record holding a label takes it everywhere rather than in
one zone only -- a name an operator wrote down is not a name a client
may have next door to it. And a binding's hostname is held to the same
single-label rule as a client's name when it is written, so one with a
dot or an underscore in it is refused naming the rule and not accepted
and then answered from nowhere. That rule is the write path's and
applies from the build that introduced it: a hostname an earlier build
accepted is left exactly as it is, no migration rewrites or refuses
one, and it goes on being skipped by the read above -- a configured
name no query is answered from. Rewriting such a binding is what
surfaces it, the write being refused and naming the rule, which is how
an operator finds the ones they have.

Only a **live** lease holds a name. A lapsed row is one nothing holds
the address under, so answering from it would publish an address that
is free -- and the name would be out of the next client's reach until
something swept the table, which is a dependence on the sweep this
store does not take on anywhere else.

**Two labels are published for nobody: `ns` and `hostmaster`.** They
are the labels the DNS front-end derives a name from in front of every
zone a network publishes -- the host the apex NS names and the mail box
the SOA names -- and a projection answering at one of them is a name
the zone describes itself with answering as somebody else's machine.
`ns.<suffix>` is the one that matters: a resolver that followed the
delegation would reach whoever holds the label, and on a network that
accepts client names the label arrives in option 12 of an
unauthenticated DHCPv4 packet. So both reads above answer nothing for
them and `client_name_holder` says nobody holds them, which is what
makes the forward and the reverse agree: a front-end that held the name
back on its own forward path would still have handed the client the
name as the reverse of its address.

A **record** an operator wrote at one of those names is published
exactly as any other record is. The reservation is of the label a
projection would be published under, not of the name, and the
front-end's own precedence at `ns.<suffix>` is in
[dns.md](dns.md#the-apex-ns).

It is a reservation at the read, like the rest of this order, and for
the same reasons with one more: a client's name arrives in a packet and
cannot be answered with an error, an operator's binding would be
refused a label that is a legal label, and a network's first zone is
often published after its bindings were written. The row goes on
recording the name that was asked for; the DHCPv4 front-end's note says
which of the two reasons a client was given no name, so an operator is
not left looking for a collision that is not there. The labels and the
room a zone suffix leaves for them are the one list
(`DERIVED_LABELS`), so a third derived name reserves its label and
widens that bound at once.

## The lease lifecycle

Three states, of which only two are rows:

- **Unleased.** There is no row for `(network, address)`.
- **Held.** There is a row whose expiry instant is still ahead of
  the clock, and it names the holder.
- **Expired.** There is a row whose expiry instant has passed.
  Nothing holds the address. This is not a stored state and no
  write produces it: it is the *same row*, read later.

| From | By | To |
|------|----|----|
| Unleased, Expired | acquiring, with the address named | Held, under a new lease id |
| Unleased, Expired | allocating, with the address chosen here | Held, under a new lease id |
| Held | allocating, where the holder already holds it | Held, same lease id, later expiry |
| Held | renewing | Held, same lease id, later expiry |
| Held, Expired | revoking | Unleased |
| Expired | sweeping | Unleased |

Two transitions are absent on purpose. There is no way to move a
held address to a different holder in one step without saying so:
an acquisition against an address another client holds is refused
and names the holder, and taking it requires revoking the lease,
which is something a consumer has to ask for. And there is no
renewal of an expired lease -- the address was free in the interim
and may have been given away, so the honest answer to a client
renewing something lapsed is that it must acquire again, which
issues a new lease id because the holding ended.

**A lease id is the sequence number at which its current holder
acquired the address**, so it changes when and only when the address
changes holder. A renewal keeps it; an acquisition issues a new one.
Derived from the store's own order it is deterministic in a test,
needs no generator, and is already a position a consumer can compare
against its stream. It is paired with the epoch outside the table,
a sequence number from a restored file meaning nothing on its own.

**A lease is recorded against the highest-precedence attribute the
client presented**, by the same order a binding lookup walks, so a
client is identified the same way whether it is being matched
against configuration or being given an address. Asking whether an
existing lease is *this* client's is the other question, and it is
answered by whether the client still presents the attribute the
lease was recorded against: a client that has since begun presenting
something of higher precedence has not become a different client,
and treating it as one would hand it a second address while refusing
it the first. The converse is a real limitation and is stated in
*Known gaps* below.

### Expiry is absolute and lazy

A lease carries the instant it expires, as seconds since the Unix
epoch, not a duration and a start. A row whose instant has passed is
expired at the moment it is read -- by every read and by every
allocation -- whether or not anything has swept it. A lease is held
while the clock is before its instant and expired from the instant
itself, and every statement spells that same rule.

The sweep therefore has exactly one job, which is to turn expiries
into events so that a consumer watching the history hears that an
address was given up rather than inferring it from a timestamp it
was left to compare itself. It is an observability mechanism and not
a correctness one: nothing waits for it, so a sweeper that dies
cannot cause a double allocation. Nothing built later should come to
depend on it having run.

Time arrives through an injected clock, so a test advances it on
command rather than sleeping. A test suite with real waits in it
gets made faster by somebody eventually, and the thing they shorten
is the margin the test was measuring.

### Which address a client with none is given

The order is RFC 2131 section 4.3.1's, which specifies four steps,
introduced by SHOULD rather than MUST:

1. the address the client already holds under a live lease;
2. the address it held under a now-expired or released lease, if
   that address is in the pool and not already allocated;
3. the address it asked for in the Requested IP Address option, if
   that address is valid and not already allocated;
4. a new address from the pool.

The row is `lease-address-selection-order` in
[provenance.md](provenance.md). Two things in teneral's
implementation of it are *not* from that source and are named there
as the project's own: which address the last step picks, the section
being silent and teneral taking the lowest free one; and the reading
of "valid" as falling inside one of the network's configured ranges,
there being nothing else in this daemon for an address to be valid
against.

An address a binding reserves is not offered from the pool. An
address held for a machine that is switched off must not go to
somebody else.

A network with nothing to allocate is refused with the reason, and
the two reasons are told apart because they have different fixes: a
network with no range allocates nothing by design, and the caller
probably meant to assert an address rather than ask for one, while a
network whose ranges are full is an operational problem.

### The durability point

A lease that has been acknowledged to a client and then lost to a
power cut is a duplicated address: the store will hand the same
address to somebody else, and the first client will keep using it.
That is the project's failure mode in its purest form, so the order
is fixed. **The store commits durably, and only then is the lease
returned to the caller that may acknowledge it.** Never the other
way round, and never with the commit deferred to a batch.

Two halves make that true. The write connection runs with
`synchronous = FULL`, which under the write-ahead log is what makes
a commit `fsync` -- `NORMAL` does not, so it is durable against a
process crash and not against losing power, and losing power is the
case that produces the duplicate. And the lease a write hands back
is built after its transaction has committed, from the values it
wrote, rather than being available any earlier. The store offers no
operation that lets a caller see a lease before it is committed.

The cost is one `fsync` per lease transaction. If that ever proves
too expensive, the honest fix is batching acknowledgements, not
weakening the commit.

## Tokens and write attribution

A token is a secret a consumer presents, a set of networks it may
reach, and a set of things it may do in them. There are four
capabilities -- read, write, watch and admin -- and `admin` covers the
operations that are about the store rather than about a network in
it: minting and removing tokens, listing them, and minting an epoch.

**Tokens are a trait of their own and not resources of
`BindingStore`.** A token's answer *is* which networks may be
reached, so there is no network for its methods to take, and the
rule that every operation names its network is the one thing the
crate boundary exists to make mechanical. Forcing a token in anyway
means forcing a network on to the event its mutation would emit, and
the event log's `network` column is not nullable: a sentinel name
collides with a real network, because names here are opaque and `*`
is legal; a nullable column breaks every reader of the log; and a
mutation that returned a position without appending an event would
claim a place in an order it is not in. So a token mutation emits no
event and returns no cursor, and its audit is the row itself -- who
minted it, when, and when it was last presented.

**Only the hash of a secret is stored.** The secret is 32 bytes the
engine generated, rendered as hex and returned in plaintext exactly
once, from the mint that created it. Verification hashes what was
presented and looks the hash up, so the plaintext never reaches a
comparison and nothing above the store holds any hashing logic. No
key-derivation function is used, and that is a decision rather than
an omission: there is no guessable input for one to defend, so it
would only make every handshake slower.

**A token never widens, and the store is where that is enforced.** One
predicate decides it for all three operations: a caller may act on a
token whose scope is inside its own, where the every-network form is
contained only by itself, because it reaches networks that do not
exist yet. So a mint is refused if it would grant a network outside
the minter's scope or a capability it does not hold; a removal is
refused for a token outside the caller's scope, because taking a
credential away breaks whatever was using it; and a listing is
*filtered* to the tokens inside the caller's scope rather than
refused, because a network's name is its identifier and saying that a
token for some other network exists says that the network does. All
three need `admin`, the operations on credentials being the
operator's own.

The owning peer -- a local process connecting as the uid the daemon
runs as -- has no scope and may do all three to anything, which is
how the first token comes to exist without a password, a token file
or a secret printed at startup. The rules live here rather than only
in whatever serves the socket because an authorisation rule checked
in one caller is a rule the second caller skips, and the consequence
of skipping these is a token that can mint itself a wider one or
delete another network's.

**Every write names its actor**: a token, a local peer's uid, or a
named part of the daemon. It is rendered into one `TEXT` value and
never parsed back -- nothing reads it as structure, and a token
removed this morning is still the answer to "who configured this".
It is stamped on the event and on the row, because the history is
bounded and the resource is not: only the log can say who made a
write that has since been superseded, and only the row can still say
who made the write that produced the state something is answering
with now.

Both are readable. Every resource a read returns carries a
`written_by`, every event carries its actor, and each resource's
event state carries the same value under the same key -- so a
consumer applying a stream and a consumer reading a resource get one
answer rather than two. The event's own column is not redundant with
its state, and a deletion is why: a deletion's state is the absence
it reports, so the column is the only place the remover can be
named.

## The event log, the cursor and the epoch

A **cursor** is a position in the store's one order of mutations:
an epoch and a sequence number. The sequence is assigned when a
mutation commits, is never issued twice, and increases over every
network's mutations together. The epoch says whose sequence numbers
these are, so that a consumer presenting a remembered position is
told "carry on from here" rather than being handed a different
history's events under numbers it recognises.

There is deliberately no ordering implementation on a cursor.
Comparing two is meaningful only once their epochs are known to
match, and an `Ord` that quietly ignored the epoch would make the
meaningless comparison the easy one to write.

A cursor is not a timestamp, and **the order is not causality
between networks**. Two networks' events are interleaved by nothing
more than when they arrived; the sequence exists so that a stream
can be resumed, not so that something in one network can be shown
to have caused something in another. Within one network the order
is meaningful and is the order the store applied the changes in.
The store can do nothing to enforce that beyond saying it, which is
why it says it on the cursor, on each event, and on each method
that returns one.

The log's sequence column is `INTEGER PRIMARY KEY AUTOINCREMENT`,
and the keyword is load-bearing. A bare rowid is the largest in use
plus one, so SQLite reuses the numbers of deleted rows -- and this
table is *designed* to be deleted from, because the retained
history is bounded. A reused sequence number hands a resuming
consumer somebody else's history while looking perfectly
well-formed, which is the failure the epoch exists to prevent,
reintroduced one layer down.

An event carries its network, its kind, the resource's identity
within that network, and the resource's **whole post-state** rather
than a delta -- so applying an event is idempotent and at-least-once
delivery is enough; a deletion is spelled as the absence of a state.
The kind is a string and the state is serialised, rather than a
column per resource, which is what makes a resource this schema does
not hold yet a migration and a variant each rather than a reshaping
of the one table every consumer reads. Every event names its network
even when it was read through a single network's history: a consumer
that learned to infer it from the question it asked is wrong the day
somebody widens the question.

### What a presented position can be told

A consumer with no position takes a **snapshot**: the current state
of one network as one event per resource, read at a single position
and carrying that position. It is a consistent view rather than a
walk that races mutations, because it is a view. A stream that then
resumes at exactly that position has no gap for an event to be lost
in and no overlap to deduplicate, because the snapshot is everything
up to and including it and a resume asks for what came after. A
network the store does not hold is refused rather than answered with
an empty snapshot: the act a consumer performs on a complete
snapshot is to delete whatever the store did not mention, so "there
is no such network" and "this network has nothing in it" must not
share an answer.

A consumer with a position reads the history, and gets one of
**four** answers. Three of them are refusals, and they are separate
values rather than one error carrying a sentence, because the layer
above has to act on them differently and a consumer must never have
to parse a message to tell them apart.

| Answer | What it means | What the consumer does |
|--------|---------------|------------------------|
| **Resumed** | The position was inside the retained history. Every event after it, in order, and the position the stream has now reached. | Carries on. |
| **Evicted** | The events after that position have been truncated. Carries the low-water mark, so what is gone is described rather than guessed at. | Takes a snapshot. |
| **Epoch changed** | The position belongs to a different store's order, so its sequence number means nothing here. | Takes a snapshot. |
| **Never issued** | The epoch matches and the position is *ahead* of everything this store has ever assigned. | Takes a snapshot. |

A resume delivers the **intermediate states**. A lease created and
then released while a consumer was away produces both events and not
neither: collapsing them would be cheaper and would make the stream
unusable as a sequence, because a consumer holding the earlier state
would never see it end.

### Learning that the order moved

A consumer that has read up to a position has to find out that
there is more, and `subscribe` is how. It hands back a receiver
carrying the latest position, which moves whenever the order does.

It carries the position and not the events, and a receiver that
missed three movements sees only the newest. That is wanted rather
than tolerated: this is a signal to go and read, and what to read is
answered by the history after the position the reader itself last
reached. A receiver is therefore not a delivery mechanism and
nothing is lost by coalescing.

The store is the only thing that can offer this, because it is what
assigns the order. The alternative is polling the history, and a
view costs a thread -- a poll per consumer per interval is a thread
per poll per consumer, which makes the signal a matter of cost and
correctness rather than of convenience.

**The position it reports has already been committed.** The signal
is sent on the writer thread, after the transaction that moved the
order and before the caller that made the write is told its cursor.
A notification that outran its own commit would send every reader
to a position that is not there yet, and the symptom of that is an
intermittently empty read rather than an error. Only a movement is
sent: a read answered on the writer thread leaves the position
where it was, and waking a watcher for one would send it to read
what it has already read.

### The epoch, a restore, and the gap that is left

The epoch is generated by the engine when the database is created,
as sixteen random bytes of hex, and it lives in the file. It
separates this store's history from another store's: a fresh file at
the same path, a second daemon, a database recreated after being
deleted.

Be precise about what it does **not** cover. It does not detect this
same store restored from a file-level backup, because the restore
brings the epoch back unchanged together with a sequence counter
wound back to the backup. A consumer whose position is ahead of the
restore point is caught, by presenting a position the store never
issued -- which is what the fourth answer above is for, and why
reporting it as eviction would be wrong: nothing was discarded,
nothing was ever there. A consumer whose position is at or below the
restore point is **not caught at all**, and is served different
events under numbers it has already seen. That is the failure the
epoch is named for, and against a restore of the same file it does
not prevent it.

The remedy is an operator action rather than a mechanism: after
restoring a store from a backup, mint a new epoch before any
consumer reconnects, which makes the restored store honestly a
different store. `mint_epoch` is that operation. It replaces the
epoch in the identity row and answers with the first cursor of the
new order, so every position from the old order then fails to match
and every consumer is told the epoch changed. Minting *is*
"everybody resync", expressed as data rather than as an instruction
nobody can enforce.

Two things about it are worth being exact about.

**The sequence counter does not restart.** What comes back is the
position the store had reached, now in the new epoch, and the
numbers carry on from there. A counter reset to zero would make a
position from the old order and one from the new indistinguishable
to anything that compared sequences, which is the failure the log's
`AUTOINCREMENT` high-water mark prevents one layer down and would
be no better for being reintroduced one layer up.

**It records who minted it, and when, on the identity row.** That
row is the only place a mint can be attributed: it appends no
event, so the history says nothing about it, and the history is
bounded in any case while this answer has to outlive every consumer
that resynced because of it. `identity` is what reads the three
values back -- the epoch, the actor and the instant -- because a
column nothing selects answers nothing, which is the same reason
the resource rows' `written_by` is carried on the models. An epoch
no operator has minted reads as the sentinel every actor column
uses and a `None` instant: the epoch the create migration
generated was minted by nobody at no recorded time, and inventing
either value would make "has this store ever been minted" an
unaskable question.

`epoch` answers with a value rather than a borrow for the same
reason the mint exists -- minting replaces it, so a borrow would be
a borrow of state another caller can change.

## Retention

The history is bounded by a count of events and by their age, with
the **count as the operative bound**. The default is **50,000
events or seven days**, whichever bites first, chosen when the store
is opened rather than written into the database, both being
properties of a deployment rather than of a file.

The count leads because the event rate between a home network and a
hypervisor fleet differs by orders of magnitude, so a duration that
held a useful window for one would hold minutes or months for the
other. At a fleet's rate 50,000 events is a window measured in
hours, so a consumer restarted in seconds or partitioned for minutes
resumes and one that has been away since yesterday resyncs; at a
home network's rate it is months, which is where the age bound takes
over. In storage it is some tens of megabytes of rows. The week is
deliberately generous rather than tuned: its job is to put a ceiling
on a quiet store's log, not to shape the resume window.

None of this is a promise to a consumer. The resume path is
best-effort by construction and resync is the normal answer rather
than the error path, which is what makes these numbers safe to
change.

Two properties of the truncation are load-bearing.

It happens **in the same transaction as the write that triggered
it**, which is what makes the bound durable rather than aspirational:
a store that evicted outside the write would have a window a crash
could leave in any state, and a low-water mark that disagreed with
the log it describes.

And it only ever deletes a **prefix** of the order, expressed as a
sequence floor. The retained events are therefore always a suffix,
which is what lets one number describe completely what is gone, and
what makes "can this position be resumed" a comparison rather than a
search. The mark is a row in the database, not a counter in memory,
because a mark that reset to zero on restart would tell a consumer
whose position really had been evicted that it could resume -- and
then send it nothing.

One consequence looks like a dangling reference and is not. A
resource row records the position it was last written at, and nothing
stops that event being evicted while the row stays exactly as it is;
an address range nobody has touched for a week is the ordinary case.
The position goes on working for what a row's cursor is for, which is
"change this only if it is still what I read", a comparison of two
numbers and not a lookup in the log. What it stops being is a
position to resume a stream from, and a consumer that tries is told
the correct thing: the events after it are gone, take a snapshot.

## The diagnostics

The stated failure mode of this project is a silently wrong answer,
so a consumer needs mechanisms for noticing that it was given one.
Three of them are store operations rather than wire shapes.

**The explain operation.** Given a synthetic client identity and an
interface, it answers what the store *would* reply with no packet
involved: which network the interface resolved to, which binding
would match, which selector matched it, and which selectors would
have been consulted in what order. It converts the project's whole
failure class from something observed hours later inside somebody's
guest into a question an operator or a test can ask directly.
Reporting which network an interface resolved to is half of what
makes it a diagnostic, because an interface attached to the wrong
network looks exactly like a binding that does not match. It is the
same code path as the lookup with the packet replaced by its
parameters, deliberately: a diagnostic that reimplemented the
matching could agree with the documentation while the datapath did
something else, which would make it worse than having none.

**The per-network digest.** One cheap value per network that changes
when its configuration changes, so a consumer holding a mirror
compares one value instead of diffing everything and a mismatch means
"resync" rather than "investigate". Two things to know before relying
on it. It covers what an operator *configured* -- the network, its
attachments, its ranges, its bindings, its zones, the records in them
and the resolvers it forwards to -- and deliberately not its leases,
because a lease changes whenever a client appears and a
digest including them would answer "has anything happened" rather
than "do we still agree". And it is opaque: compare two for equality
and nothing else, and only ever two of the same network's. It is not a
hash of content, so two identically configured networks have
different digests; what it answers is whether *this* network's
configuration is still the one the consumer last saw. A change in
another network cannot move it, which is the property the whole
mechanism rests on.

**The counter that should always be zero.** Every row the store hands
back carries the network it came from, and every read that named a
network compares the two before the row becomes an answer. A
disagreement is returned as an error and counted; it is never served.
The error half is what makes it a guard rather than a dashboard: a
mechanism that notices a cross-network leak and then serves the
answer anyway has converted a bug into a metric. The counter half is
an alarm with no baseline to interpret, since in a correct store it
stays at zero for the life of the process and a single non-zero
reading is unambiguous.

Where it can fire is worth being precise about. A read that filters
on the network it was given can only return rows from that network,
so comparing them is a tautology *while the statement is right*. The
comparison is there for the statement that stops being right: a
`WHERE` clause dropped in an edit, a parameter order rotated by one,
an index or a cache keyed on an address instead of on a network and
an address. Each is a one-character change that every single-network
test passes, and each becomes a refused read and a non-zero counter
instead of a wrong answer. One read can fire from data alone, and it
is the one the control plane actually offers: a lookup given both a
network and the interface a client arrived on. Those two facts come
from different places -- the network from the caller, the interface's
network from the store -- so they can disagree, and that disagreement
is exactly the quantity the specification asks to be counted.

The count belongs to the store rather than to a network in it,
because each reading *is* a disagreement between two networks and
attributing it to one of them would hide which pair it was. The error
names both.

Two further mechanisms from the same list are properties of every
answer rather than operations of their own: each answer names the
network it came from and the position it was read at, and each lookup
names the selector that matched.

## Migrations and the pragmas

The schema version lives in `PRAGMA user_version`. Migrations are
forward-only and are applied at open, each inside a transaction. A
migration file is never edited once it has been released: a change to
the shape of a table is a new file beside it, because an edit to an
old one describes a database that only a fresh install has ever had.

**A database a newer build wrote refuses to open**, and the refusal
names both versions. Opening a schema that is ahead of the code and
interpreting it anyway is the silent-wrong-answer failure applied to
storage: the columns the code knows will mostly still be there, and
the ones it does not know about will be the ones that mattered. There
is no downgrade path, because a downgrade that drops a column drops
bindings an operator configured.

Three pragmas are set on the connections the store opens:
`foreign_keys = ON` (per connection, not a property of the file,
which is why the `RESTRICT` references above only bind because every
connection asks), `journal_mode = WAL`, and `synchronous = FULL` on
the writer.

Two of the three are already the bundled engine's defaults, which
matters for how they are tested rather than for what they do. The
amalgamation this crate compiles is built with foreign keys on and
with `synchronous` at `FULL` under both journal modes, so a test that
merely observes either behaviour passes with the pragma line deleted
and proves nothing. Each is therefore guarded by a test that builds
the precondition the default hides -- a connection with the setting
turned off -- and asserts the pragma set turns it back on. The lines
stay because the alternative is an invariant resting on a compile
flag inside a dependency's build script that nobody reads. The rule
generalises: a pragma this engine already sets is a line whose test
proves nothing unless the test constructs the precondition.

SQLite itself is compiled from the amalgamation the binding carries,
which pins the storage engine's version in `Cargo.lock` exactly like
any other dependency. Linking whatever the build image happens to
carry would make the engine's version a property of the container
rather than of the source, and in a project whose stated failure mode
is a silently wrong answer, the version of the thing that stores the
answers is not something to discover at runtime.

## What the store costs, and when SQLite stops being the answer

There is one implementation and the trait is what makes a second one
possible. Whether a second one is *needed* was left as a question to
be measured rather than guessed at, and it has now been measured: in
the Linux-bridge lab (deployment `lbrlab-netns-1798239151`,
experiments 12 and 13 in the lab's own document), a daemon serving
three networks across three network namespaces, on two vCPUs shared
with the load generator, so every rate below is a floor and the memory
figures are the only ones that are not. The DNS figures are lower than
the 5025 and 2113 [the DNS page](dns.md#a-query-is-a-store-read)
quotes from phase 6: those were taken on different hardware, and this
table is the current one. Each is the median of the readings taken for it, and
each wants to be: the slowest and fastest readings of one unchanged
arrangement differ by as much as three quarters, so a figure quoted
from one round of it would be a number about the afternoon rather
than about the daemon.

| What the daemon does | What it costs |
|---|---|
| Answer a static DNS record | 2930 a second |
| Answer a name inside a zone that nothing holds | 1578 a second |
| Answer a DHCPv4 request that only reads | 1818 a second |
| **Answer a DHCPv4 request that grants a lease** | **173 a second** |
| Serve one more namespace | one thread, 179 kB resident |
| Serve one more network | less than a resident-memory reading resolves |
| Answer one request, either protocol | one thread created and joined |

Three of those want saying in words.

**A write costs nine times what a read costs.** 173 lease grants a
second against 1578 answers a second to a name nothing holds -- the
two taken in the same rounds of one run, alternating, so that neither
of them got the warmer half of the session. That is not the datapath
and it is not the schema: it is [the durability
point](#the-durability-point), where a request that commits waits for
the disk and a request that reads does not. Every other figure here
is a read.

**A view costs a thread, and a client is what asks for one.** Counted
rather than inferred: two hundred DNS queries created exactly two
hundred threads, eight hundred and seventy-nine DHCPv4 requests
created exactly eight hundred and seventy-nine, and an idle daemon
created none. How many exist *at once* is what differs between the
two front-ends -- the DHCPv4 path answers one datagram at a time per
socket, so its concurrent views cannot exceed the interfaces an
operator configured, while [the DNS front-end](dns.md#a-query-is-a-store-read)
has no such limit. Under three clients the lab saw **81 live views
against the 64 the diagnostics report as the bound**, with nothing
refused: the bound is the control plane's and is enforced there, and
the two numbers are reported side by side exactly so that this
disagreement is visible rather than silent. See the entry in [Known
gaps](#known-gaps).

**Serving a network is nearly free and serving a namespace is almost
as cheap.** A daemon holding three networks across three namespaces is
an 11 MB process. Neither axis is where the money goes.

### The gate

**SQLite stops being the answer for teneral at the first of these a
deployment reaches:**

1. **One daemon must commit more than about 150 writes a second --
   which in practice means lease grants -- and batching its
   acknowledgements has already been tried.** That second half is not
   a formality. The threshold sits below the measured floor of 173 on
   purpose, so a deployment is warned before it reaches the limit. The
   cost of a grant is one `fsync`; [the durability
   point](#the-durability-point) names batching the acknowledgements
   as the honest answer to an `fsync` that costs too much; and no
   other store escapes the wait, because anything that may not lose
   an acknowledged lease waits for a disk as well. A deployment that
   has not batched has not yet measured what this clause is about.
2. **One daemon must serve more than about 1,400 reads a second for
   each core it is given.** This figure is a floor and not a ceiling:
   it comes of dividing the static-DNS-record reading, the cheapest
   read, taken while the load generator shared the daemon's two
   cores, so the hardware's real number is higher by a margin nobody
   has measured. The dearest read, an in-zone miss, is about 790 a
   second per core, so a deployment whose queries are mostly of that
   shape is already near twice the floor and should count against
   790 instead. A deployment that thinks
   it has crossed this clause should re-take the reading on its own
   machine, and should read the first qualification below before it
   reaches for a backend at all.
3. **The same state must be written by more than one process, or read
   from more than one machine.** This one is not a rate, and it is the
   one that ends the argument outright -- one file, one writer, one
   filesystem is a property no amount of hardware changes.

The first two are quantities a deployment can count and compare
against the table above: how many leases does a hypervisor grant in
its busiest second, and how many queries do the guests on it ask? The
third it cannot count, because it is not a quantity -- it is a fact
about the shape of the deployment, and it arrives whole on the day a
second daemon needs the same file.

Two qualifications, because a gate that is read as a licence is worse
than none.

**A wish for more read throughput is not this gate.** The read figures
say the store read *is* the cost of an answer, and the cheaper lever
for that is the per-network cache the DNS front-end deliberately does
not have, invalidated by the control plane's own cursor. A cache is a
smaller change than a backend and it is the first thing to reach for;
a second backend becomes the answer for reads only when the answers
that have to be fast are leases, which a cache cannot hold without
reintroducing the stale answer this project exists to prevent.

**The figures are a floor and a small one.** Three networks is not
hundreds, and the generator shared two cores with the daemon in every
run. A deployment measuring itself against this table should re-take
the numbers on its own hardware rather than scaling these; what
travels is the shape -- writes an order of magnitude dearer than
reads, a thread per request, and a view count a client can drive.

## Known gaps

Honest limits of what is built, each of which a later layer has to
decide about rather than discover.

- **Nothing detects that the database was restored from a backup.**
  Minting an epoch is the remedy and it is an operator's action; no
  mechanism notices that it is needed. Every detector would need
  durable state outside the database, and the restore that rewinds
  the database rewinds the directory holding that state too, so a
  detector would fail exactly when it was needed -- which is worse
  than none, because it would be trusted. What stands in for it: the
  store reports its epoch and its latest position, and a position
  the store never issued is a distinct answer that says a store has
  gone backwards.
- **A client that stops presenting its client identifier is not
  recognised as its lease's holder.** A lease is recorded against the
  highest-precedence attribute presented, so a client that supplied
  an identifier and later stops supplying one looks like a different
  client. The store cannot know that two identities are one machine;
  this is the protocol's own warning about keying on a hardware
  address, in reverse.
- **There is no "revoke that lease and *update* this binding".** The
  create form exists because the specification names it; the update
  form does not.
- **Nothing bounds how many views are live at once.** Each costs a
  thread, created and joined for that one view. `live_views` reports
  the count through the trait, so the bound is enforceable from
  above, but refusing to open a view needs a policy and an error a
  consumer expects, and those are the control plane's vocabulary --
  and the control plane's bound does not reach the datapath, which is
  why the lab has seen 81 views live against a reported bound of 64.
  [What the store costs](#what-the-store-costs-and-when-sqlite-stops-being-the-answer)
  has the figures.
- **How often leases are swept is also how long a client keeps
  getting its old address back**, the second step of the selection
  order reading the lapsed lease row that the sweep deletes. Whoever
  chooses the sweep interval is choosing both.
- **The record types an operator can configure are the address
  record, the alias and the text record.** `aaaa`, `srv` and `mx` are
  not writable. The constraint is deliberate rather than an omission:
  a type the store accepted and nothing answered would be a
  configured answer silently never given, so a type arrives in the
  same change as the code that serves it -- which is how these three
  arrived, the constrained column, the record type and the
  front-end's answer in one commit.
- **An upstream resolver is reached on the protocol's own port, and
  the resolvers of a network are consulted in address order.** There
  is no port column and no preference column, because no deployment
  has asked for either; the day one does, each is a column and a
  migration.
- **Nothing refuses a zone whose suffix no interface's addressing
  would ever produce a query for.** A zone is a suffix an operator
  wrote, and the store has no view of what a client will ask.
- **A forwarded name added while a daemon runs is not served until it
  restarts.** The front-end reads the rows when it builds a network's
  catalog, because which handler a name reaches is routing and is
  decided before any read can happen; a zone and a resolver have the
  same bound. The store cannot say so at the write, which does not know
  what is running, and the daemon's startup line names the forwarded
  names it started with.
- **A DHCP option's values are bounded one code at a time and not as a
  sum.** Each is refused above 255 octets, and nothing bounds what seven
  of them add up to in one reply. A bound on the write path could not be
  made honestly from here: this store does not know the suffix a network
  publishes, the client's own name or what the client said it could
  accept. See [the DHCPv4 front-end page](dhcpv4.md#configuring-an-option-value).
- **A name changing hands is not an event.** When the lease holding a
  name lapses, the next claimant's name is answered with at the next
  read -- which is the behaviour this store wants and is also a name
  changing owner with nothing announced. A consumer watching the
  history sees the lease events and has to derive the rest, and a
  projected record has no event of its own by design.

## Related documents

- [api-design.md](api-design.md) -- the control plane this store sits
  under, the five demands in their own words, the watch primitive's
  wire half, and the selector precedence argued at length.
- [provenance.md](provenance.md) -- where each behaviour came from.
  The store's two RFC-cited rows are
  `selector-client-id-over-chaddr` and
  `lease-address-selection-order`.
- [ARCHITECTURE.md](https://github.com/shakenfist/teneral/blob/develop/ARCHITECTURE.md)
  -- the layers this store is layer zero of.
- [development.md](development.md) -- how to build, lint and test,
  including `scripts/check-store-trait.sh`, which checks the two
  things about the traits' shape that fail silently.
