# Phase 7a: teneral for a home LAN

## Planning effort

**High.** This phase touches the binding store's schema, the bytes
of a DHCPv4 answer, the record types a zone can hold and the rule
that decides whether a query leaves the box. Every one of those is
on the master plan's own list of what high effort is for, and the
last is the one that can leak a name out of a network that was
told it was authoritative.

The master plan specifies no separate review effort for this
phase. The step table names one per step.

## Scope

Phase 7 was sketched as one thing -- "Home IPAM v1: a single
binary, a systemd unit, packaging, and the first real deployment
on the operator's own network" -- and the survey found it is two,
in two repositories, with the second unable to start until the
first lands. It is therefore split, and this file plans the first
half.

**Phase 7a, here.** What the operator's own LAN needs from
teneral's libraries and cannot get today. The survey measured
that gap against the real configuration rather than guessing at
it, and it is five DHCPv4 options plus two that are derived and
must become configurable, two DNS record types, a name shape the
validator refuses, an apex NS record, a per-name forward
override, and a socket whose death nobody notices. The proof is
a lab deployment serving a faithful replica of the LAN's
configuration.

**Phase 7b, next, in its own repository.** The home IPAM, named
`skep` -- the web interface built from vendored `sfui`, the
authenticating proxy, the systemd unit, packaging, and the
cutover of the real LAN. It links these libraries and it will
need one more thing from them, below.

Explicitly out of scope here:

- **The cutover itself.** 64 static reservations, 175 A records
  and a household do not move on the strength of a lab replica
  and a CLI. The cutover is 7b's, behind an interface that can
  show an operator what the store believes before it believes it.
- **How an authenticated identity maps to a scope**, which is
  `docs/api-design.md`'s fifth *Left open, deliberately* bullet
  and the one library gap 7b will still have. It is left to 7b
  deliberately: the bullet says it "wants deciding against a real
  authentik configuration rather than on paper", 7b is the phase
  that has one in front of it, and a scope model designed here
  against an imagined proxy is the paper the bullet warns about.
  It is library work, so it lands in this repository as part of
  7b, the way phase 9 lands in `shakenfist` and records its merge
  there.
- **AAAA and `ip6.arpa`**, per open question 6. One AAAA record
  exists in the LAN's zone and it is `@ IN AAAA ::1`, a loopback
  literal at the apex that answers nothing; it is dropped at
  cutover rather than served. No other AAAA record exists in any
  of the twelve zones, so IPv6 staying out of the plan costs this
  deployment one line of a zone file.
- **DHCPv4 options 150 and 249.** Both appear in the LAN's
  `dhcpd.conf` and the survey checked what it looked like it
  checked: both are *defined* there and never *set*. Option 150
  is a boot server address and belongs with PXE in phase 10.
- **Splitting a long option across instances** per RFC 3396; see
  decision 5.
- **The recursion-available bit and the Extended DNS Error**, the
  two items `docs/dns.md` records as blocked on the DNS library's
  shape rather than on a choice. Both want the response header
  reachable from a zone handler, which may mean a change to
  `hickory`, and sending anything to a project that is not ours
  needs the operator's approval in the session that sends it.
  They are also not load-bearing for this deployment: the LAN's
  clients reach Pi-hole, which is the recursor, and teneral would
  sit behind it as the authoritative server for twelve zones.
- **Zone transfer, DNSSEC, DoT, DoH and QUIC**, unchanged from
  phase 6. bind9 serves these zones with no secondary and no
  notify, so nothing on this LAN consumes a transfer.

## What the survey found

The master plan's phase 7 paragraph was written on 2026-11-21 and
is wrong in one load-bearing way and stale in two smaller ones.
Each is corrected at its source in this phase's first commit.

**The reference implementation on the operator's own network is
not dnsmasq.** The whole plan's provenance discipline is built
around dnsmasq, because that is what Shaken Fist runs and what
the lab can lawfully measure. The home LAN runs **bind9 and
isc-dhcp-server as host packages**, with **Pi-hole v6 in docker**
in front of bind -- the two sharing port 53 on `oahu` by listen
address, Pi-hole owning `192.168.1.8:53` and bind moved to
`127.0.0.1:53`. That is in `33fl`'s `docs/dns.md`, with a stated
invariant this phase must not break: DNS and DHCP run from the
`[infrastructure]` play **before** `docker.yml`, because a docker
engine restart that takes DNS off the LAN hangs sudo and PAM on
every dependent host, including the ansible session doing the
restart. So what teneral replaces here is ISC's pair, not
dnsmasq, and it must coexist with Pi-hole by listen address.

This does not change the provenance rule and it is important
that it does not. dnsmasq remains the measured reference, because
it is the one the lab runs and the one whose behaviour the rig
compares against; bind9 and isc-dhcp-server are what the *target
configuration* is read from, which is a statement about what to
serve rather than about how to serve it. Everything this phase
adds is either cited to an RFC section, where the encoding is
specified, or measured against dnsmasq in the lab, where the
policy is not. No code and no behaviour is taken from bind9 or
from isc-dhcp-server, both of which are MPL-2.0 and neither of
which may be copied into an Apache-2.0 tree.

**The DHCPv4 front-end cannot serve this LAN, and the reason is
structural rather than a missing option.** `ServerFacts` holds an
address and a prefix, and its own documentation at
`teneral-dhcp/src/wire/answer.rs:183` says the interface's
address "is also the server identifier, the router and the
nameserver". On this LAN those are three different hosts: the
router is `192.168.1.3`, the resolver is `192.168.1.8`, and the
DHCP server is neither. Phase 5's choice to derive everything
from the arrival interface was right for Shaken Fist, where the
gateway *is* the server, and it is simply false here. Beyond
that, `dhcpd.conf` sets five option kinds teneral has no
encoder for: 4 time servers, 42 NTP servers, 44 NetBIOS name
servers, 119 domain search, and 121 classless static routes. The
encoder at `answer.rs:572` writes ten options and documents
itself as infallible because "every option written below is a
fixed width", which three of the five are not.

**The DNS front-end cannot serve this LAN either, and
`docs/dns.md` already says so in four rows of its own limits
table.** A static record's type is constrained to `a` at
`teneral-store/src/migrations/0010_zones.sql:165`, where
`db.home.stillhq.com` holds 11 CNAME and 6 TXT records among its
175 A records. The limits table says adding a type "means adding
it in three places in one commit -- the store's constraint, its
record type and this front-end's answer -- and the first consumer
to ask for CNAME, TXT or SRV is what should drive it." This is
that consumer. The same row notes that a record name is letters,
digits and hyphens, so `_acme-challenge` -- which is both a TXT
record's name in the zone and a zone of its own -- is refused by
`canonical_dns_name` at `teneral-store/src/ops.rs:325`. A third
row records the missing apex NS as a measured divergence
"tolerable only because nothing here delegates or transfers",
which stops being true when twelve zones move onto it.

**One shape in the LAN's DNS has no equivalent at all.**
`_acme-challenge.home.stillhq.com` is declared in
`named.conf.local` as `type forward; forward only; forwarders {
1.1.1.1; 8.8.8.8; };` -- a name *inside* an authoritative zone
that must be sent upstream rather than answered. Phase 6's
decisions 10 and 11 make a zone's miss an authoritative NXDOMAIN
that is never forwarded, which is the correct default and the
exact opposite of what this name needs. A certificate renewal
that cannot see its own challenge record is a renewal that fails,
so this is not a nicety.

**The schema was built for this.** The zones migration's comments
anticipate both changes rather than resisting them: the `rdata`
column is TEXT because "the value has to be able to hold whatever
a later record type's data is", the key is
`(network, name, type, rdata)` so that a second type needs no
migration of the first, and the `upstream_resolver` table's
comment says of its own missing port column that "the day
something asks, it is a new file beside this one". So this phase
adds files beside the existing ones and changes none of them.
That is a real result and it is worth saying plainly: the phase
6 schema does not have to be reopened.

**A dead DNS socket is a worse defect in a house than in a
lab.** `docs/dns.md` records that a DNS socket which fails is
reported only when the daemon stops, so "a daemon whose DNS
server has died keeps running and keeps handing out leases that
name it as the resolver -- the configuration this front-end
exists to make honest, broken again and quietly." On a LAN whose
DNS failure mode is hanging sudo on every host, that is in scope.

**Three stale claims, none of them new -- and three was a floor: 7a-i
counted ten, in six files.** The survey found these three.
`docs/releasing.md`
opens its own process section with "**Nothing here can run
yet.** ... there is no GitHub repository behind them: no remote to
push a branch to, no merge queue to land it through". The master
plan's *Future work* carries "The GitHub side of the build and
review arrangement is not set up, and cannot be until the
repository exists." And the master plan's Execution prose says
phases 2, 3 and 4 landed without a pull request "because there is
still no remote", which was true when it was written and is a
tense error now. The repository has existed since 2026-11-27 and
three pull requests have merged through the queue.

Issue #6 already tracks this class of claim, but it names
`docs/development.md` and `AGENTS.md` and no others. Both of those
had been corrected by phase 6 by the time this survey ran, so the
issue's own two files were done and the class was wider than the
issue saw. This phase corrects every live claim of the kind that 7a-i
found, which was ten in six files that the issue does not name (the
count is in 7a-i's execution notes), and reports on the issue rather
than closing it.
`docs/releasing.md` also says "Packaging is a decision for the
phase that gives the daemon something worth installing", which is
7b, not here.

**What was checked and found correct.** The IPAM's repository does
not exist: no `tinyipam` and no `skep` among the 41 repositories
in the `shakenfist` organisation, which is why 7b starts by
creating one. `sfui` exists and is vendored by
`tools/vendor.sh <consumer>/static/sfui`, with
`tools/vendor.sh --check` reporting drift and a fleet-wide
`sfui-vendor` audit doing the same daily, so 7b's interface has a
mechanism rather than a plan. `teneral-api`'s client is real and
sufficient for a consumer: `Connection` with `request`,
`request_collection` and `watch`, and a `Watch` that holds the
cursor and reconnects, at `teneral-api/src/client.rs`. Every
library crate but the store is `publish = false`, and
`teneral-api/Cargo.toml` says why -- "the consumer in view links
this out of the tree rather than out of a registry" -- so 7b
takes a git dependency by design rather than by accident.

## Decisions

### 1. A DHCPv4 option value is a row keyed `(network, code)`

Not a column per option. The reference implementation's own
configuration grammar is `dhcp-option=<code>,<value>`, the LAN's
is `option <name> <value>` against a code definition, and both say
the same thing: an option is a code with a value, and a server
that models it as a column has to migrate to learn the next one.

So a new migration file adds `dhcp_option (network, code, value)`
with `cursor_seq` and `written_by` like every other resource, the
network leading the key as every key in this schema does. `value`
is TEXT holding the canonical rendering of whatever the code's
type is, for the same reason `static_record.rdata` is TEXT: the
only question asked of it is equality, and the layer above
parses and writes back one rendering so that one value cannot
become two rows.

The alternative -- widening `ServerFacts` with a field per
option -- was declined because it puts the answer's shape in the
type system, which sounds like the safer choice and is the thing
that makes option 42 a schema change.

### 2. A configured value overrides the derived one; absence keeps it

Teneral derives option 3 from the interface's address and option
6 the same way. That stays the default, and it stays the default
for a reason rather than for compatibility: in Shaken Fist's
topology the gateway *is* the server, so the derived answer is the
right one and configuring it per network would be 1,000 rows
saying what the interface already says.

A row for code 3 or 6 replaces the derived value. No row leaves
it alone. Option 1, 28, 51, 53, 54, 58 and 59 are **not
configurable**: a mask, a broadcast address and the lease timers
are facts about the interface and the network that a configured
value could only contradict, and a server that lets an operator
state a mask that disagrees with the one the kernel holds has
built a way to be silently wrong.

### 3. Only the codes a consumer has asked for

Codes 4, 42, 44, 119 and 121 get encoders, and 3 and 6 become
configurable. Not 249, not 150, and nothing else -- both are
defined and never set in the LAN's `dhcpd.conf`, and the argument
is `docs/dns.md`'s own about record types: a code nothing serves
would be a configured answer that is silently never given. A
`CHECK (code IN (3, 4, 6, 42, 44, 119, 121))` mirrors
`selector_kind`'s constraint in `0003_bindings.sql` and
`static_record`'s `type` constraint, and for the same reason: the
list exists in the code too, and the duplication is the point.

### 4. An option whose value the code cannot encode is refused on
the write path

`canonical_dns_name` refuses a name the front-end could not
answer for, at write time, where an operator is present to be
told. An option value is the same case: a malformed address list,
a domain-search name too long for RFC 1035's label rules, a
classless route whose prefix length exceeds 32. The write path
parses the value by code, encodes it, keeps the canonical
rendering and returns a refusal naming the code and what was
wrong with the value.

### 5. An option that would exceed 255 octets is refused, not split

RFC 3396 defines how to split a long option across several
instances of the same code. Teneral will not, and this was written
as a deliberate narrowing with a cost -- **on the premise that the
reference implementation does split, which 7a-a measured and
found false.** The reference refuses the configuration outright
above 255 octets of value and does not start
(`dhcp-overlong-option-refused-at-configuration`), and between that
limit and the room left in a reply it accepts the value, logs
`no space left in packet` and sends the reply with the option
missing (`dhcp-option-without-room-is-dropped-silently`). No
splitting was observed at either limit, and option 52 was never
used to spill into `sname` or `file`. So the refusal below is what
the reference does at the first limit and the narrowing is only
against the second: teneral refuses what the reference would have
accepted and then dropped.

The reason is the encoder's infallibility. `Answer::encode` is
documented as infallible because every option it writes is a
fixed width, and that is not an incidental comment -- it is why
there is no error path through the one function that builds the
bytes a hostile client will read. Variable-length options arrive
in this phase, and there are two ways to keep that property:
split long values at encode time, which needs a second encoding
and a length computation inside the infallible function, or
refuse at write time a value that could not be written. The
second keeps the fallible part where an operator is standing and
leaves `encode` as it is.

What it costs: a domain-search list or a route table that does
not fit in one option cannot be configured at all. The LAN's
values are 31 octets of domain search with both names written
out in full -- 20 as the reference encodes them, because it
compresses the shared suffix
(`dhcp-domain-search-is-compressed`) -- and 5 of classless route,
so the bound is nowhere near either way.
**7a-c found a third behaviour above those two, and it is the one
this decision did not have a position on.** Between 255 octets of one
value and the room left in a reply, the store accepts and `encode` is
documented as sending an answer whole rather than truncating it -- "a
floor and not a size". So teneral neither refuses nor drops: it sends
a larger reply than the reference would. Seven options at the accepted
maximum, with a suffix and a client's name beside them, is 2,386
octets of DHCP message, where RFC 2131 section 2 obliges a client to
be prepared for an options field of 312 octets and so for a message of
576 octets of IP datagram -- 548 of DHCP message once the IP and UDP
headers come off.

Three things were established before deciding what to do about it.
**RFC 2131 does not make honouring the client's stated maximum a
requirement on a server.** Section 3.5 says a client SHOULD send
option 57 "to let the server know how large the server may make its
DHCP messages", and the only server-side rule anywhere in the document
is Table 3 in section 4.3, which says a server MUST NOT *include* that
option in an OFFER, an ACK or a NAK. No section caps a reply by it.
**RFC 2132 section 9.10 sets the option's minimum legal value at 576
octets**, which is the same number section 2 already obliges a client
to accept, so a client that sends one is asking for more rather than
for less. And **teneral does not read option 57 at all**: it is not a
field of the parsed request, so the front-end could not respect a
stated maximum today even if it decided to.

So nothing bounds the total, and this phase does not fix it. The
reasons are in the risk below rather than here, and the consequence for
this decision is that `LARGEST_OPTIONS_BYTES` does **not** grow to
cover seven options at their refused maximum: a two-kilobyte
reservation on every answer in order to size one nobody will ever
configure is the wrong trade, and a worst-case constant that is
satisfied by an answer no client must accept asserts nothing worth
asserting. The constant is replaced by an exact per-answer
computation, which reserves what each answer needs and is a second
statement of the option set that a test can hold the encoder to.
Definition of done item 14 is corrected where it was written.

**The length the refusal is made against is the value written out
in full, with no compression**, and 7a-b chose that rather than
committing the store to an encoder that did not exist yet. The
asymmetry is what decides it: compression only ever shortens a
value, so the uncompressed length is an upper bound on whatever
any conforming encoder produces -- it can refuse a value a
compressing encoder would have fitted, and it can never accept one
that would not fit. The second of those is the failure that
matters, because `encode` is infallible and has nowhere to report
it. The cost is the eleven octets the LAN's search list would save
by compression, against two hundred and twenty-four of headroom,
so no real configuration meets the difference. 7a-c's encoder is
therefore free to compress, and the obligation it inherits is one
direction rather than an equality: what it writes for a value the
store accepted must be no longer than
`DhcpOptionValue::encoded_len` says.

### 6. CNAME is chased within the network's own zones, one hop at
a time, and the chase stops at the first target that is not ours

A resolver sent only a CNAME will re-query for the target and get
the right answer, so returning the alias alone is correct and
costs a round trip. Chasing it and returning both records in one
answer is what bind does and what a client expects.

The decision is to chase, within one network's zones only, and to
return the CNAME alone when the target falls outside them -- a
target in another network's zone is not reachable from this
catalog by construction, which is the isolation property, and a
target on the public internet is the forwarder's business and not
this zone's. A chase is bounded at **eight** hops and a loop
answers with the records gathered so far rather than failing,
because a configured loop is an operator's mistake and a
`SERVFAIL` tells them less than a truncated chain does.

This is the decision a reviewer is most likely to argue with, and
the argument against it is good: chasing means one query does
several store reads, phase 6 measured the store read per query
deliberately, and decision 2 of that phase put a `ZoneHandler`
over the store precisely so there was nothing cached to go stale.
Eight hops of chasing is eight reads. The answer is that the
number is bounded, that the LAN's eleven CNAMEs all point one hop
at an in-zone A record, and that the measurement in the
definition of done is what settles it rather than this paragraph.

**7a-a measured it, and the decision survives on both halves.**
The reference chases within the names it itself holds, to any
depth, returning the whole chain in one answer with `aa` set, and
it does so whether or not the client asked for recursion
(`dns-cname-chased-within-held-names`). It stops at a target it
does not hold and returns the alias alone with NOERROR -- not
NXDOMAIN, not SERVFAIL, and not forwarded, with a willing
upstream configured and both recording stubs' logs empty
(`dns-cname-to-a-name-not-held-answered-alone`). That is this
decision's rule, measured.

Two details of it are teneral's own and are now narrowings rather
than matches. The reference has no small bound: a thirteen-hop
chain came back as fourteen records in one answer, so the eight
hops here are teneral's choice and the `docs/provenance.md` rows
say so. And the reference never answers a looping chase, because
a configured loop stops it starting at all
(`dns-cname-loop-refused-at-startup`) -- which is a third option
this decision did not consider, and a better-shaped one given that
decision 7 already refuses a collision on the write path. The
policy here stays as written, because teneral's records arrive one
at a time over an API rather than all at once from a file, so
there is no moment at which the whole graph is in front of a
validator; but a reader who wonders why teneral does not simply
refuse the loop should know that the reference does.

**7a-h priced the chase in the lab, and the eight reads cost less
than a denial this project already ships.** On one machine, with
one worker and a window of 32: a static address record answers 3054
queries a second, a chase of one hop to an address 3085 -- inside
the run-to-run spread, so the second read is not visible at all
when nothing is competing for the cores -- a chase of two hops
2838, a chase cut at the bound of eight 1817, and a name inside the
zone that nothing holds, which walks the whole precedence and
derives an SOA to deny with, 1440. So the worst case this decision
permits for a CNAME is **cheaper than the authoritative NXDOMAIN
phase 6 shipped**, and the argument that chasing is too expensive
has to be made against that denial first. At two workers on two
vCPUs, where the generator and the daemon contend, one hop costs
about 18% against the static record and eight hops about 38%. The
figures are in the lab repository's experiment 10 with their method;
phase 6's own 5025 and 2113 were taken on a faster processor, which
is why the comparison that matters is between the rows rather than
between the tables.

### 7. A CNAME and another type at the same name are refused on
the write path

RFC 1034 section 3.6.2: if a CNAME is present at a node, no other
data may be. The store's key is `(network, name, type, rdata)`
and will happily hold both, so this is a rule the write path
enforces, in both directions -- a CNAME refused where a record of
another type exists, and a record refused where a CNAME does. It
has to consider the projected names too: a CNAME written at a
name a binding or a lease already projects would shadow a host,
and the precedence from phase 6's decision 7 lives on the read
path, where a refusal cannot reach. So the refusal is for a
static record colliding with a static record, and a CNAME that
collides with a projection loses on the read path exactly as a
static A record does, which the definition of done asserts.

**This decision missed a third collision, and the automated review
of the pull request found it.** A zone's apex answers two records
nobody wrote -- the SOA and the NS derived from the suffix -- so a
CNAME at a suffix is a node holding a CNAME and other data just as
surely as one at a name holding an address record. Neither derived
record is a row, so the read this refusal makes cannot see them;
unlike the projection, though, a suffix *is* a row and does not
change between queries, which makes this one decidable on the
write path rather than a precedence on the read path. It is
refused from both sides: an alias at an existing suffix, and a
zone created at a name an alias already stands at.

### 8. An underscore is a record name's business, not a hostname's

`canonical_dns_name` refuses an underscore because its callers
include the hostname a DHCP client asks to be called, and RFC
1123 section 2.1 is clear that a host name's labels are letters,
digits and hyphens. `_acme-challenge` is not a host name. RFC
2181 section 11 says plainly that a DNS name may hold any binary
label and that the letter-digit-hyphen rule is a restriction on
host names rather than on names.

So the one validator becomes two. A static record's name allows
an underscore in any label; a hostname -- a binding's, a lease's,
and the one a client sends in option 12 -- does not, and the
existing refusal tests for a client-supplied name with an
underscore stay exactly as they are. Two validators rather than a
flag, because a flag on one function is a single place where the
wrong caller gets the wrong rule and no test can see it.

**7a-a measured both halves, and they come out differently.** The
record-name half agrees with the reference, which accepts an
underscore in any label of a configured name, for every record
type measured, and answers for it unrewritten
(`dns-underscore-accepted-in-a-configured-record-name`). The
hostname half does not: the reference accepts `kettle_1` from a
client in option 12, echoes it back, writes it to its lease file
and publishes it in the zone forward and reverse without a word in
its log (`dhcp-underscore-accepted-in-a-client-supplied-name`).
The split stands, because RFC 1123 section 2.1 is an independent
source and a name teneral publishes in a zone of its own is a name
it should be able to stand behind -- but it is teneral choosing the
specification over the reference's behaviour, not teneral matching
it, and the differential corpus records that as a divergence
rather than omitting it.

**7a-d found a third kind of name that this decision's two
categories do not cover, and it takes the hostname's rule.**
`canonical_dns_name` was also called for a **zone's suffix**, at
three sites, and a suffix is neither a record's owner name nor a
host's own. It now goes through the host-name validator, and the
argument is this decision's own RFC 2181 reasoning applied one
level up. A zone's suffix is what gets appended to a one-label
host name to make the name teneral publishes for a binding or a
lease, and RFC 1123 section 2.1 restricts a host name *entire*
rather than its first label -- so a suffix holding an underscore
would make every host name that zone publishes a name that cannot
be a host name, which is the exact refusal the strict rule exists
for. Relaxing the suffix would therefore reintroduce, one label
further out, the thing the strict rule is there to stop.

It costs a zone whose suffix itself needs an underscore, and
nothing has asked for one: none of the LAN's twelve zones has one,
and the relaxation the record types need is per record name and is
unaffected -- a zone suffixed `home.stillhq.com` publishes
`_acme-challenge.home.stillhq.com` inside itself without
difficulty. The configuration that looked as though it needed an
underscored suffix is the one this phase replaces, where
`_acme-challenge.home.stillhq.com` is declared a `type forward`
zone of its own; here that is a `forward_name` row and not a zone,
so the suffix it needs is the enclosing one.

**A fourth caller, and a read path that had to move with the
split.** A domain search list's names (option 119) take the
host-name rule too, RFC 3397 section 2 carrying them in RFC 1035
section 3.1's encoding of a host name, and a search suffix no host
could be reached under would be a value with nothing to append it
to. And the *read* path -- the canonicalisation a query name goes
through -- takes the **record** name's rule, because it is the read
a query reaches and the names it has to look up are the names the
store can hold: a query for `_acme-challenge.home.stillhq.com`
answered as a name nothing holds would have undone the relaxation
on the way out. The name a client sends in option 12 keeps the
host rule, which is a separate function from the query read for
exactly that reason.

### 9. A forward override is a new table, not a nullable column on
`upstream_resolver`

The reference implementation spells both with one directive,
`server=1.1.1.1` and `server=/name/1.1.1.1`, which argues for one
table with a nullable name. Declined. An upstream resolver is
what a network forwards *everything* it is not authoritative for
to; a forward override is a named exception that beats the
zone's authority. Those are different facts and the table whose
primary key has a nullable component is the one where "the
network's default resolvers" becomes a query with an `IS NULL` in
it, which is how a default ends up a special case of an
exception.

`forward_name (network, name, address)` then, in its own
migration file beside `0010_zones.sql`, with the name canonical
per decision 8 and the address carrying the same two CHECK
constraints every address column here carries. No port column,
for the reason the resolver table gives. A name with no rows
forwards nothing and the zone answers authoritatively, which is
the safe default and needs no flag.

**7a-a found that the reference cannot do this at all in the
configuration teneral is in, and that is the most consequential
thing it found.** The override works where the domain is merely
served locally. Declare the same suffix an authoritative zone and
the override is not consulted: the name answers with an
authoritative NXDOMAIN carrying the zone's SOA and nothing reaches
the configured resolver
(`dns-forward-override-ignored-in-a-declared-zone`). A teneral
zone is a declared zone, so there is **no reference behaviour to
compare this feature against** in teneral's own shape, and the
only measurements the differential corpus can cite for it were
taken in a configuration teneral does not have. That raises what
the test burden in 7a-e has to carry rather than changing the
design: the stub upstream's record of what it was asked is the
whole of the evidence, because there is no second implementation
to agree with.

### 10. The override is matched by exact name, and by suffix only
where the operator writes the suffix

A row matches the name and every name beneath it at label
boundaries, which is what `type forward` on a zone means and
what the reference's `server=/name/` was measured doing:
`x.<name>` and `deep.y.<name>` both reached the configured
resolver, and a name that merely contained the same labels did
not (`dns-forward-override-matches-at-label-boundaries`).

**This decision was first written claiming that such a row covers
`_acme-challenge.<host>.home.stillhq.com`, and 7a-a showed that it
does not.** That name is not beneath
`_acme-challenge.home.stillhq.com` -- it is the same first label
under a different parent -- and the reference answered it from the
zone without consulting the override at all. Nothing matches it
short of a row per host, and the same is true of a `type forward`
zone in the configuration this phase is replacing, so this is a
property of the shape rather than a gap in the implementation. A
per-host challenge name therefore needs a row of its own, or the
certificate that wants it has to use a challenge at a name a row
does cover. Stating it the other way round, as this paragraph
originally did, would have had 7a-e build a matcher to satisfy a
requirement no row can express.

The precedence is: the longest matching `forward_name` row wins;
if none matches, the zone answers authoritatively. A row whose
name is not inside any of the network's zones is refused on the
write path.

**7a-e found a second name that has to be refused for the same
reason the first does, and this decision did not have one.** A row
whose name *is* one of the network's zone suffixes passes the test
above -- a zone's apex is inside the zone -- and covers the zone
entire, which is not an exception to a zone's authority but the
removal of it: every record an operator configured in that zone
would stop being answered, with nothing saying so. That is the
silent drop this plan is arranged against, so it is refused on the
write path too, naming the zone, because the remedy is to stop
publishing the zone rather than to spell the row differently. It
is also what keeps the front-end's routing honest: with both
refusals in place a forwarded name is strictly deeper than the
suffix of the zone it sits in, so it cannot collide with a zone's
own catalog entry and the longest-match rule needs no tie-break.
**That last sentence was true of the rows and not of the table,
and the automated review of the pull request found it.** The
refusal asked its question of the zones that existed when the row
was written, so the same pair of rows was reachable by writing
them in the other order -- a zone, a forwarded name deeper inside
it, then a zone at that forwarded name -- and the catalog would
then register a forwarder over a zone handler at one name and
answer the whole zone from a resolver. The zone write path
therefore refuses the mirror, and the zone *removal* refuses a
zone with a forwarded name still inside it, which would otherwise
leave a row excepted from no zone's authority: the row the first
refusal exists to prevent, reached by removing rather than by
writing. The invariant is a property of the table with all four in
place. The original reason given for that refusal -- that such a
row changes nothing, because the network's upstream resolvers
already forward a name it was never authoritative for -- is
**false against the reference**, which accepts such a row and
sends that name to the resolver the row names instead of to the
default
(`dns-forward-override-outside-the-local-domains-is-accepted`).
The refusal stays, on a narrower and honest reason: this table's
job is to carve an exception out of a zone's authority, and "which
resolver does a name outside my zones go to" is a different
question that `upstream_resolver` does not answer per name and is
not being extended to here. An operator who wants that is asking
for a feature nothing has asked for yet.

**That was still a claim about one kind of row, and the second
review round found the two it left out.** Those four refusals
covered the zone and the forwarded name in both orders; nothing
asked about a *record* at or beneath a forwarded name, and
nothing asked about a zone published *beneath* one. Both are the
same walk reaching the deeper catalog entry first: a forwarder
written over a record's name takes that record's answers, and a
zone written under a forwarder takes that subtree back from it,
which is the renewal an exception exists for failing for one
host. What the table now keeps is the whole relation rather than
a list of pairs -- a forwarded name is deeper than every zone
this network publishes and has nothing of the network's beneath
it -- and the two write paths that can put something underneath
one read a single statement, so they cannot come to disagree
about what covering means. A zone published *above* a forwarded
name stays accepted, which is the one direction that must not be
refused: that is where an exception lives, and the first attempt
at this round's fix refused it, which is why there is now a test
that writes one.

### 11. The apex NS record is derived, and names a host the zone
also answers for

Phase 6's decision 6 made a zone carry a suffix and a TTL and
derived everything else. The NS record follows: a zone's apex
answers NS with `ns.<suffix>`, and `ns.<suffix>` answers A with
the address of the interface the query arrived on -- the same
address option 3 and 6 default to and the same one the SOA's
MNAME is built from. Nothing is configured and nothing can
disagree.

This closes a divergence `docs/dns.md` records rather than
inventing a behaviour: the reference's declared authoritative
zone was measured emitting an apex NS, and teneral was not. The
rig's divergence assertion for it is replaced by a comparison.

**7a-a measured the apex NS twice more and found half of this
decision is a divergence after all.** The NS record itself
compares: a declared zone's apex answers NS with the configured
server name, and the SOA's MNAME and RNAME are built from that
same name rather than from the apex
(`dns-authoritative-apex-ns-follows-the-auth-server-name`), which
also refines phase 6's `dns-authoritative-zone-soa-fields` -- that
row read MNAME as the apex itself, which was true of the one
configuration it measured and is not the rule. A domain the
reference merely serves locally has no apex NS at all, as it has
no apex SOA (`dns-local-domain-has-no-apex-ns`), which completes
the half `docs/dns.md` left unmeasured.

The second half does not compare: **the reference publishes an
apex NS naming a host inside its own zone and then answers
NXDOMAIN for that host**
(`dns-authoritative-zone-does-not-answer-for-its-own-ns`). Its
delegation is lame by construction. Teneral answering A for
`ns.<suffix>` is therefore a deliberate improvement on the
reference rather than a reproduction of it, and the rig's case
compares the NS record and declares the address record divergent.
That is worth saying plainly, because this decision's own heading
-- "names a host the zone also answers for" -- is the part the
reference does not do.

### 12. A dead DNS socket is fatal, as a dead DHCPv4 socket is

One task and one cancellation handle per served network, so that
the first socket to fail stops the daemon with an error naming
the interface and the network. The asymmetry `docs/dns.md`
records -- DHCPv4 fatal, DNS silent -- is not a design and the
row says so. A daemon that keeps leasing addresses while naming
itself as a resolver it no longer runs is the precise failure
this front-end exists to prevent.

**One task per served network is not enough, and 7a-f found out
why.** The resolver library's `block_until_done` drains every
socket task a server owns before it returns: a task that fails
records its error and the loop carries on waiting for the others.
So a server owning both the UDP and the TCP socket for one
interface says nothing about a dead UDP socket until the TCP
listener has also ended -- which is the silence this decision is
about, one layer further in. The granularity is therefore one
server and one watcher per **socket**, two per served interface,
sharing one catalog and one set of counters. The sentence above
stands as the intent and this is how it is met.

**"The first socket to fail" is the first socket to be *read* after
it failed, which 7a-h measured and this decision did not say.** A
socket destroyed under the process from outside is not a socket that
reports anything by itself: the error is delivered to the next read,
so in the lab the daemon sat for sixty seconds with both of its UDP
sockets destroyed and nothing to answer on them, and stopped one
second after the next query arrived. The detection is therefore
sound and prompt where queries are arriving -- a household's clients
ask constantly -- and the window on an idle network is bounded by
whatever next asks a question rather than by this daemon. Closing it
would mean polling a socket nobody is using, which is a cost on
every served interface for a failure nothing is yet noticing; it is
not done here, and the bound is written down so that a reader of the
log dates the failure to the destroy and not to the line.

### 13. The lab proves it, and the house waits for 7b

The definition of done's last item is a lab deployment serving a
**replica of the LAN's configuration**: one network carrying the
real option values, a zone holding CNAMEs and TXT records and an
`_acme-challenge` forward override, reverse answers, and enough
reservations to be a population rather than an example. Driven by
the debugging client and nothing else, as phase 6's lab was.

The real cutover is 7b's, and the reasoning is not timidity. 64
reservations and 175 records entered through a CLI, by hand, with
no interface that can show an operator the store's belief before
they commit to it, is a worse configuration system than a file in
git -- which is what `33fl` has today. The IPAM is the thing that
makes teneral a better place to keep this than `config/bind/`,
and until it exists the cutover trades a reviewable file for an
unreviewable database.

### 14. Phase 7 is split into 7a and 7b, and nothing is renumbered

The letters are not elegant and the alternative was worse.
Renumbering phases 8 to 11 would make stale every reference to
one of them in the completed phase files, which are the historical
record of what each phase shipped and are not rewritten after the
fact. Thirty-six such references exist, across five of the six.
A letter in two file names costs less than a rewritten record,
and the only
mechanical cost is that a `<plan>-phase-NN-` branch-name
convention now has a branch it cannot parse, which degrades to
asking rather than to guessing wrong.

## Step plan

Steps run in the order below. 7a-a is first for the reason phase
6 established the hard way: a decision taken before the
measurement is a decision the measurement may contradict, and
three of phase 6's did. 7a-b before 7a-c and 7a-d before 7a-e,
because a front-end cannot answer from a table that does not
exist. 7a-g needs 7a-b and 7a-d landed. 7a-h needs everything.
None of these may run in parallel in one worktree: two
`pre-commit` runs in one tree trip over each other.

| Step | Effort | Model | Isolation | Brief for sub-agent |
|------|--------|-------|-----------|---------------------|
| 7a-a | high | opus | none | Measure the reference implementation for everything this phase ships, before any of it is built. Deploy `playbooks/linux-bridge-lab-debian-13.yml` from `private/homelab-deployments-lfs` -- **deploy it yourself and record the deployment identifier with the kernel and dnsmasq package versions**, because the master plan's *Future work* records that phase 5 left one running on purpose and phase 6 found it reaped. Run dnsmasq by hand with everything on argv and `--conf-file=/dev/null`, as every other measurement in this project does. Ten questions, each becoming a row in `docs/provenance.md` scoped to this deployment and each with a capture retained outside both repositories beside its digest: (i) the wire order and encoding of `dhcp-option=3,<addr>` and `6,<addr>` when they are given explicitly rather than defaulted, and whether the position differs from the defaulted case phase 5 measured; (ii) where options 4, 42, 44, 119 and 121 land in the order, each alone and all together, since phase 5 established that the order is measured and not ours to choose; (iii) the exact bytes of option 119 for `home.stillhq.com` and `stillhq.com` -- specifically whether RFC 1035 section 4.1.4 name compression is used between the two names, which RFC 3397 section 2 permits and which changes the length; (iv) the exact bytes of option 121 for a default route via one router (`0, 192, 168, 1, 3` in the LAN's spelling) and for a /24 route, against RFC 3442 section 2's destination descriptor; (v) what the reference does with an option value too long for one option -- whether it splits per RFC 3396 or refuses -- which decision 5 declines to copy and should record what it declined; (vi) **whether a CNAME is chased**: configure `cname=alias,host` with an `address=`/hosts entry for `host`, query the alias for A, and record whether the answer holds the CNAME alone or the CNAME and the A, what the `aa` bit says, and what a chase to a name the server does not hold produces. This is the measurement decision 6 may be rewritten against; (vii) a TXT record via `txt-record=`, its rdata encoding for one string and for two, and what an A query for a TXT-only name answers; (viii) whether an apex NS is emitted for a `local=`-only domain as well as for a declared authoritative one, since `docs/dns.md` records the measurement only for the latter; (ix) **the forward override**: with a domain served locally, configure `server=/_acme-challenge.<domain>/<upstream>` and record whether a query for that name and for a name beneath it leaves the box, whether a sibling name in the same domain still gets an authoritative denial, and what happens when the override's name is not inside any local domain. Use a stub upstream that records what it was asked, as phase 6's tests do, so "nothing left" is recorded as a measurement rather than inferred from an absent answer; (x) an underscore label in a configured name, and whether the reference accepts it as a record name and as a client's option 12 hostname -- the two halves of decision 8. Where a measurement contradicts a decision above, **say so in this step's execution notes and correct the decision at its source**; do not work around it. Tear the lab down when the step is complete and record that you did. Commit subject: "Measure what a home LAN asks of the server." |
| 7a-b | high | opus | none | The store's DHCPv4 option table. A new migration `0013_dhcp_options.sql` beside `0010_zones.sql`, taking the schema to 13: `dhcp_option (network TEXT NOT NULL REFERENCES network(name) ON DELETE RESTRICT, code INTEGER NOT NULL, value TEXT NOT NULL, cursor_seq INTEGER NOT NULL, written_by TEXT NOT NULL, PRIMARY KEY (network, code))` `STRICT`, with `CHECK (code IN (3, 4, 6, 42, 44, 119, 121))` mirroring the `selector_kind` constraint in `0003_bindings.sql` and `static_record`'s `type` constraint in `0010_zones.sql:165` -- read both, and carry a comment saying the same thing theirs do about why the list is duplicated in the code. No index beside the primary key: the only question asked is "every option this network sets", which the key's leading column answers in the order the key holds. **Write-path validation per decision 4**, in `teneral-store/src/ops.rs` beside `canonical_dns_name` at `:325`, which is the pattern: parse the value by code, refuse what the encoder could not write, and store the one canonical rendering so a value cannot become two rows. Codes 3, 4, 6, 42 and 44 are lists of IPv4 addresses, at least one, canonically rendered dotted-quad and comma-separated; 119 is a list of domain names, each label letters, digits and hyphens per RFC 1123, refused if a label exceeds 63 octets or the name 255; 121 is a list of `<prefix-length>,<destination>,<router>` triples with the prefix length 0 to 32 and the destination's host bits zero. **Also refuse per decision 5** any value whose encoded length would exceed 255 octets; the encoder lands in 7a-c, so compute the length here from the canonical form and leave a test asserting the two agree once both exist. Trait methods on the store: a write, a remove and a per-network read, network-scoped and cursor-returning -- `scripts/check-store-trait.sh` enforces both and will fail the commit otherwise, so read it first. Behaviour tests in `teneral-store/src/behaviour.rs` including **two networks setting the same code to different values and each reading back its own**, which is the two-network isolation test the master plan requires of anything touching the store. Commit subject: "Hold a network's DHCP option values." |
| 7a-c | high | opus | none | Encode and serve the options. `teneral-dhcp/src/wire/answer.rs`: read `encode` at `:572` and `ServerFacts` at `:160` first, including the doc comment at `:183` saying the address "is also the server identifier, the router and the nameserver", which is the sentence this step makes conditional. Add encoders for codes 4, 42 and 44 (RFC 2132 sections 3.6, 8.3 and 8.5 -- a list of addresses, four octets each, length a multiple of four), 119 (RFC 3397 section 2, with the compression question answered by 7a-a measurement (iii) rather than chosen) and 121 (RFC 3442 section 2: one prefix-length octet, then only the significant octets of the destination, then four octets of router; a prefix length of 0 contributes no destination octets, which is the LAN's default route and the case most likely to be got wrong). Mirror the existing `push_address`/`push_text` helpers and their round-trip tests. Configured values override the derived option 3 and 6 per decision 2; everything else stays derived, and options 1, 28 and the timers are not configurable. **The derived options' order is measured and is not yours to choose** -- phase 5 put option 15 tenth for this reason and `docs/dhcpv4.md:152` records why. **The order of the five configured codes that have no derived value is yours to choose, and this row claimed the opposite until 7a-c corrected it.** What 7a-a measured is that the reference's order for a configured option is the reverse of the order it appeared on its own command line (`dhcp-configured-option-order`), and that configuring 3 and 6 moves option 15 from tenth to eighth (`dhcp-configured-router-and-resolver-position`) -- an artefact of how a configuration file was written rather than a protocol fact, and nothing teneral could read off, its values arriving keyed `(network, code)` with no configuration order to reverse. So choose a deterministic order, document it where the encoder is, and have the rig assert the divergence for a configured answer rather than comparing it or deleting the case. `encode` stays infallible: the store refused anything unwritable. `LARGEST_OPTIONS_BYTES` is **not** grown to cover seven options at their maximum -- see decision 5's third behaviour and the risk below -- so the reservation becomes a per-answer computation and the test asserts it against the answer it builds. Differential cases in `teneral/tests/differential/`, citing the `docs/provenance.md` rows 7a-a wrote, for each new option alone and for the LAN's full set together. Commit subject: "Serve the options a LAN's own routers need." |
| 7a-d | high | opus | none | CNAME and TXT records, and the name shape they need. Three places in one commit, which is what `docs/dns.md`'s limits table says adding a record type costs: the store's constraint, its record type, and the front-end's answer. (1) A migration `0014_record_types.sql` widening `static_record`'s `CHECK (type IN ('a'))` to `('a', 'cname', 'txt')` -- SQLite cannot alter a CHECK, so this is the table rebuild the migration writes out explicitly, forward-only like every other migration here. (2) The canonical rdata for each: a CNAME's is a canonical domain name, a TXT's is its character-strings, each at most 255 octets per RFC 1035 section 3.3, canonically rendered so equality stays sound -- the `rdata` column is a primary-key component and `0010_zones.sql`'s comment above it explains what that demands. (3) **Decision 8's split of the name validator**: `canonical_dns_name` at `teneral-store/src/ops.rs:325` becomes two functions, one for a record name allowing an underscore in any label (RFC 2181 section 11), one for a hostname that does not (RFC 1123 section 2.1), with every existing caller re-pointed deliberately -- the client-supplied option 12 name and a binding's hostname keep the strict rule and their refusal tests must pass unchanged. (4) **Decision 7's collision rule** on the write path, both directions, with the projection case asserted on the read path instead. (5) `teneral-dns`: answer CNAME and TXT, and chase a CNAME per decision 6 as 7a-a measured it -- within the network's own zones, bounded at eight hops, stopping at a target that is not ours. (6) `teneral/src/cli.rs:583` documents the record type as "`a`, which is the only one a zone publishes"; that sentence and the surrounding help text change here. Two-network tests throughout: the same alias in two networks pointing at different targets, each answered from its own. Differential cases citing 7a-a's rows (vi), (vii) and (x). Commit subject: "Answer the types a real zone holds." |
| 7a-e | high | opus | none | The forward override and the apex NS. (1) A migration `0015_forward_names.sql`: `forward_name (network, name, address)` per decisions 9 and 10, with `cursor_seq` and `written_by`, the network leading the key, the name canonical per 7a-d's record-name validator, the address carrying the two CHECK constraints every address column in this schema carries, and no port column -- `0010_zones.sql`'s comment on `upstream_resolver`'s missing port explains the precedent. Refuse on the write path a name not inside any of the network's zones. (2) `teneral-dns`: the longest matching row wins and sends the query to that row's addresses; no match leaves phase 6's authoritative denial exactly as it is. **This is the one change in this phase that lets a name inside our own zone leave the box, so it is the one to test hardest**: a stub upstream that records what it was asked, per phase 6's pattern, binding a distinct loopback address on port 53 because an upstream is keyed `(network, address)` with no port column; assertions that the configured name and a name beneath it leave, that a sibling does not, and that **a name configured in one network does not leave in the other** -- two networks, same zone suffix, override in one only. Read phase 6's `teneral-dns/src/upstream.rs` and its tests before starting, since the per-network forwarder and its unshared cache are the structure this hangs off. (3) The apex NS per decision 11: `ns.<suffix>` at the apex, with an A record for that name at the arrival interface's address, derived like the SOA. `teneral-dns/src/reverse.rs:118` and `:328` already match `SOA | NS` at the origin and are where the reverse zone's half goes. Replace the rig's divergence assertion for the apex NS with a comparison. **The rest of this instruction contradicted 7a-i's row and is corrected here.** It said to update the apex-NS row in `docs/dns.md`'s limits table rather than deleting it, where 7a-i's row and definition of done item 26 both say the row goes; the row goes. Its content -- "a zone's apex holds its SOA and nothing else, so an NS query at the apex is NODATA" -- is simply false once the record is derived, and the limits table is a list of what this front-end does *not* do, so an apex NS that now works is not an entry in it. The divergence worth keeping is the opposite one, where teneral does *more* than the reference by answering an address for the name the NS gives, and that is not a limit either: it lives in the rig as a declared divergence and in `docs/dns.md`'s prose about the apex, both of which 7a-i's row already covers. 7a-e therefore leaves `docs/dns.md` entirely to 7a-i, as 7a-d did. Commit subject: "Forward one name, and name the zone's server." |
| 7a-f | medium | sonnet | none | Notice a dead DNS socket, per decision 12. `docs/dns.md`'s limits table row "Noticing that a DNS socket has died" states the problem and the shape of the fix: the library reports a dead socket only to whoever awaits the server, so this needs a task and a cancellation handle per served network. Read `teneral/src/dns.rs` for how the servers are started and `teneral/src/dhcp.rs` for what the DHCPv4 side does when its socket fails, which is the behaviour to match -- fatal, with an error naming the interface and the network. The daemon's shutdown path must still be graceful for the ordinary case; what changes is that an unexpected server exit becomes an error rather than a value nobody reads until the daemon stops. Leave `docs/dns.md` untouched: 7a-i owns that page and deletes the limits-table row and the sentence offering the authoritative-answer counter as the field signal, since it stops being the only signal. Commit subject: "Stop when the DNS server stops." |
| 7a-g | high | opus | none | The control API and the debugging client. Operations over the two new resources -- `dhcp_option` from 7a-b and `forward_name` from 7a-e -- following exactly the shape phase 6 used for zones, records and upstreams: read `teneral-api/proto/teneral.v1.proto` and `docs/control-api.md` together, because `scripts/check-api-docs.sh` asserts every operation is documented and every documented operation exists, and it will fail the commit for either half. The widened record types from 7a-d change the existing record operations' validation rather than adding operations. Capabilities unchanged: these are per-network resources, so `read`/`write`/`watch` over the token's scope, with a refusal test per operation for a token scoped to another network -- the pattern phase 4 established and the only thing that makes the scope real. Widen `teneral/src/client.rs` and `teneral/src/cli.rs` to reach every new operation; the existing test that names every operation in the schema rather than counting subcommands is what proves it, so that test is the one to extend. Watch events for both new resources, with the event kinds following the existing naming. Commit subject: "Reach the new resources over the API." |
| 7a-h | high | opus | none | The lab, serving a replica. Deploy `playbooks/linux-bridge-lab-debian-13.yml` again, record the deployment identifier with its kernel and package versions, and run **teneral** on it configured as a replica of `192.168.1.0/24`: option 3 at a router that is not the server, option 6 at a resolver that is not the server, options 4, 42 and 44 at that resolver, option 119 with two search domains, option 121 with a default route; a zone with A records, at least three CNAMEs including one pointing outside the zone, a TXT record, an `_acme-challenge` forward override pointing at a stub upstream, reverse answers, and **at least 64 reservations**, which is the LAN's real count and the difference between a population and an example. Configure all of it with the debugging client and nothing else, as phase 6's lab was, and keep the second network configured differently throughout so every result is also an isolation result. Measure: a client receiving the full option set and a capture proving the bytes; `dig` showing the CNAME chase, the TXT, the apex NS and an authoritative denial for a sibling of the forwarded name; the stub upstream's record of exactly which names reached it; and the store read per query for a chased CNAME against phase 6's figures of 5025 and 2113 queries a second, which is the number decision 6's cost should be argued from. Then **kill the DNS server's socket from outside and confirm the daemon stops**, which is 7a-f's only end-to-end proof. Tear the lab down and say so. Where the replica cannot be made faithful, say which part and why rather than narrowing the claim quietly. Commit subject: "Serve a replica of the LAN in the lab." |
| 7a-i | medium | sonnet | none | Documentation and fold-back. No front-end code. (1) `docs/dhcpv4.md`: the option table at `:141` gains five rows and two of its existing rows become conditional; the paragraph at `:152` about measured order needs the new positions; a section on configuring an option value, what each code's value looks like, and the two refusals -- an unencodable value and one over 255 octets with decision 5's reasoning. (2) `docs/dns.md`: CNAME and TXT with the chase rule and its bound, the forward override with the isolation argument and the test that holds it, the apex NS; and in the limits table, **four rows change rather than being appended to** -- "Any record type but an address record" narrows to what is still missing (SRV, MX, and AAAA for a different reason), "An apex NS record" goes, "Noticing that a DNS socket has died" goes, together with the sentence in it offering the authoritative-answer counter as the field signal (7a-f made it stop being the only one), and the record-name sentence about underscores is corrected. (3) `docs/binding-store.md`: the two new resources. (4) `ARCHITECTURE.md`: only if the shape changed -- it did not, so check and say so rather than editing. (5) `AGENTS.md`: only conventions that changed, which is the split name validator and nothing else; every line there costs context on every task. (6) `docs/provenance.md`: 7a-a's rows are already there, so this is a consistency read rather than a write. (7) **Fold back into the master plan**: phase 7's row becomes 7a and 7b, the sketch paragraph is rewritten against what the survey found -- the reference implementation on the operator's own network being bind9 and isc-dhcp-server rather than dnsmasq, which is the load-bearing correction -- the *Future work* entries this phase closes or rewrites, and new entries written in full rather than named: the RFC 3396 split declined in decision 5, **the unbounded total size of a reply carrying several configured options, which 7a-c found and this plan's risks state in full -- option 57 unread, no drop policy measured, and no honest total bound available on the write path**, options 249 and 150 and why they were excluded, SRV and the record types still missing, the identity-to-scope mapping 7b needs from these libraries, and the stale pre-repository claims this phase corrected, **which were ten in six files and not the three the survey found nor the two this row first said**, with a note that issue #6 names two files, both already corrected, and the ten were elsewhere. (8) Correct every live pre-repository claim: the survey's three -- `docs/releasing.md`'s "Nothing here can run yet", the master plan's *Future work* entry on the GitHub side, and the master plan's Execution prose saying phases 2, 3 and 4 landed without a pull request "because there is still no remote" -- and whatever else a search of the tree finds, which is the other seven. Completed phase files are the historical record and are not edited. Commit subject: "Document what a home LAN needs." |

## Risks and mitigations

**The CNAME chase decision may be wrong.** Decision 6 chooses to
chase, and 7a-a measures whether the reference does. Three of
phase 6's decisions met evidence that contradicted them, and the
only reason that was cheap is that the measurement came first.
*Mitigation:* 7a-a runs before 7a-d, its brief says to correct
the decision at its source rather than work around it, and the
management session checks the measurement against decision 6
before approving 7a-d's brief.

**The forward override is a hole in the isolation story, and it
is the one this phase could ship a leak through.** Every other
behaviour here is per-network by construction -- a catalog the
socket picks, a table the network leads. This one deliberately
sends a name from inside a zone out to the internet, and a bug
that matched too broadly would forward names the operator never
listed, one query at a time, exactly the shape of the reverse
leak phase 6 found in the reference's default configuration.
*Mitigation:* the longest-match rule is tested against siblings
and ancestors, a row outside the network's zones is refused on
the write path, the two-network test has the override configured
in one network only, and 7a-h's stub upstream records every name
it was asked so the lab result is a list rather than an absence.
The management session reads that list against what was
configured.

**`encode`'s infallibility is load-bearing and this phase is
where it could be lost.** The function that builds the bytes a
hostile client reads has no error path, and that is a property
worth more than the options it is about to gain. *Mitigation:*
decision 5 keeps the fallible part at the write path; the
definition of done asserts the capacity constant against a
worst-case answer rather than against a number somebody wrote
down; and 7a-c's brief says so explicitly.

**A migration per step is three migrations in one phase.** Phase
6 shipped three and the third arrived mid-phase when a decision
was extended, which is recorded in its definition of done as an
item that was wrong rather than met. *Mitigation:* the schema
reaches 15 here and the number is asserted rather than assumed;
a store created by 0001-0012 must open, report no options and no
forward names, and answer a query, with no operator writing
anything. If a fourth migration becomes necessary, the definition
of done item is corrected where it was written, as phase 6's was.

**Nothing bounds the options of one reply as a sum, and this phase
leaves it that way.** The store refuses a value above 255 octets, one
code at a time; `encode` sends an answer whole; and seven codes at
that bound is 2,386 octets of DHCP message where RFC 2131 section 2
obliges a client to be prepared for 548. On the link this deployment
uses that is also two IP fragments. **This is a defect rather than a
divergence, and it is deliberately not fixed in 7a.** Three reasons.
Fixing it properly means a request-aware budget -- teneral does not
read option 57, so it has nothing to budget against yet, and reading
it is a parser change with its own measurement to take. It also means
a policy for which option is dropped first when the budget is spent,
which is a decision with nothing to measure it against: 7a-a measured
only that the reference drops with a log line
(`dhcp-option-without-room-is-dropped-silently`) and never which
option it chooses. And the obvious cheaper fix -- a total bound on the
write path -- cannot be made honestly from the store, whose rows know
nothing of the suffix the network publishes, the client's own name, or
what the client said it could accept.
*Mitigation:* the configuration this phase exists to serve is 59
octets of options, a reply of 412 against the 548 a client must
accept, and both numbers are asserted by a test rather than argued
here. The worst case is asserted too, as exceeding that bound, so it
fails the day somebody bounds it and does not say so. 7a-i carries it
into the master plan's *Future work* in full, with what a fix would
need.

**The lab gets reaped.** Phase 5 left a deployment running on
purpose and phase 6 found it gone, out of sixty-two instances on
`sfcbr`. *Mitigation:* both 7a-a and 7a-h deploy for themselves,
record the deployment identifier with the kernel and package
versions their rows are scoped to, and tear down when done. No
step depends on another step's deployment surviving.

**The replica is not the house.** 7a-h proves the configuration
can be served in a lab with synthetic clients. The LAN has real
clients -- printers, a Unifi stack, Home Assistant, whatever
holds a DHCP lease and a stale cache -- and a lab result is not a
cutover. *Mitigation:* this is why the cutover is 7b's and why
decision 13 says so in full rather than leaving it implied. 7b's
plan should carry a rollback that is editing `config/bind/` and
`config/dhcp/` back into place, which is available for exactly as
long as those files are not deleted.

**Phase 7b is blocked on a decision this phase declines to
make.** The identity-to-scope mapping is library work that 7b
cannot do from another repository. *Mitigation:* it is recorded
in *Future work* by 7a-i, and `plan-blockers` carries it as a
note on this plan so that 7b's planning starts from it rather
than discovering it.

## Definition of done

Every item is checkable, and the management session runs it
rather than ticking it.

1. `make test` passes, and the count is recorded in the
   execution notes alongside phase 6's 499 so the change is
   visible.
2. `make lint` is clean with `-D warnings`, including the
   standalone `cargo check --frozen -p teneral-store`.
3. `make deny` reports advisories, bans, licences and sources ok
   with `exceptions` still `[]`, and the crate count this phase
   adds is recorded -- measured, not predicted. The expectation
   is zero: nothing here needs a new dependency.
4. `pre-commit run --all-files` passes, all thirteen hooks,
   including `check-store-trait.sh` and `check-api-docs.sh` over
   the new methods and operations.
5. The schema version is **15**, the migrations are forward-only,
   and a store created by 0001-0012 opens, reports no DHCP
   options and no forward names, and answers a DNS query and a
   DHCPv4 request unchanged, without an operator writing
   anything.
6. `scripts/check-store-trait.sh` reports each new method as
   network-scoped and cursor-returning, and a copy of the trait
   with a new write's `network` parameter removed still fails it.
7. `scripts/check-api-docs.sh` reports every operation documented
   and every documented one present, and fails when one of this
   phase's operations is removed from either side.
8. Every new operation is reachable from the debugging client,
   asserted by the existing test that names them rather than by
   counting subcommands, and 7a-h's lab was configured with that
   client and nothing else.
9. Options 4, 42, 44, 119 and 121 are emitted with the bytes RFC
   2132 sections 3.6, 8.3 and 8.5, RFC 3397 section 2 and RFC
   3442 section 2 specify, asserted against a capture rather
   than against the builder's inputs. The derived options' positions
   each cite a `docs/provenance.md` row from 7a-a; the five
   configured codes' positions cite none, because 7a-a measured that
   there is no such fact to cite, and the order teneral chose for them
   is documented with its reasoning where the encoder is. The rig's
   case for a configured answer asserts the order as a divergence and
   compares every option's own octets.
10. An option 121 value whose prefix length is 0 encodes to five
    octets -- one length octet, no destination octets, four
    router octets -- which is the LAN's default route and the
    case a reader of RFC 3442 gets wrong.
11. A network with a row for code 3 is answered with that value
    and a network with no such row is answered with the
    interface's address, in one test with two networks, which is
    decision 2 in a single assertion.
12. Options 1, 28, 51, 53, 54, 58 and 59 cannot be configured:
    the store refuses the code, and the refusal names it.
13. An option value whose encoding would exceed 255 octets is
    refused on the write path, and the refusal names the code and
    the length; no value is ever split across option instances.
    7a-a measured the reference refusing at that same limit and
    never splitting, so the corpus records an agreement there; the
    divergence it has to record instead is the second limit, where
    the reference accepts a value that does not fit in the reply
    and drops it with only a log line, and teneral refuses it.
14. `Answer::encode` is still infallible -- it returns `Vec<u8>`
    and not a `Result`. **The rest of this item was wrong and is
    corrected here.** Asserting a worst-case answer against the
    capacity a constant reserves is satisfied by growing the constant,
    which says nothing about whether the reply is one a client can
    receive; and the worst case is two kilobytes, which is not a
    reservation to make on every answer. So three assertions replace
    it, each against a number that means something. The capacity an
    answer reserves equals the length it encodes to, for every shape
    of answer there is, which is what holds the length computation and
    the encoder to one option set. A household's whole option set,
    with a suffix and the longest client name there is, fits inside
    the 548 octets of DHCP message RFC 2131 section 2 obliges a client
    to accept -- 412 of them. And an answer carrying every
    configurable option at the maximum the store would accept
    **exceeds** that, at 2,386 octets, which is asserted rather than
    left to be discovered: it is the risk below, in a form that fails
    if somebody fixes it without saying so.
15. A CNAME is answered and chased, and **this item said "exactly
    as 7a-a measured the reference" beside two things the reference
    does not do, which is a contradiction corrected here.** Two
    parts match and are compared: the chase itself, within the
    names the server holds, returning the whole chain in one
    answer with `aa` set
    (`dns-cname-chased-within-held-names`); and a target outside
    the network's zones answered with the CNAME alone, NOERROR,
    not NXDOMAIN and not forwarded
    (`dns-cname-to-a-name-not-held-answered-alone`). Two parts
    diverge and are asserted as divergences rather than omitted.
    The reference has **no** bound -- a thirteen-hop chain came
    back as fourteen records -- so the eight hops are teneral's
    narrowing, and the corpus case for that chain declares
    `answer-count` and `answer-records` divergent so that moving
    the bound fails it. And the reference never answers a looping
    chase at all, a configured loop stopping it from starting
    (`dns-cname-loop-refused-at-startup`), which teneral cannot
    copy: its records arrive one at a time over an API, so there
    is no moment at which the whole graph is in front of a
    validator. There is therefore no reply to compare a loop
    against, and the loop's answer -- the chain up to the name
    that closes it, NOERROR, logged -- is pinned in
    `teneral-dns`'s behaviour tests instead, with the test name
    saying which of these it pins.
16. The same alias in two networks, pointing at different
    targets, is answered from its own network in both, and a
    CNAME whose target is a name the *other* network holds is
    answered with the CNAME alone.
17. A TXT record round-trips one string and two, refuses a string
    over 255 octets with a refusal naming the bound, and an A
    query for a TXT-only name is NOERROR with an empty answer and
    the SOA in the authority -- NODATA, as phase 6's decision 11
    has it, with the test name saying so.
18. A CNAME at a name holding another type is refused, and a
    record of another type at a name holding a CNAME is refused,
    each with a refusal citing RFC 1034 section 3.6.2 -- and a
    second CNAME at a name holding one is refused too, that being
    other data as far as the first is concerned. **The last clause
    of this item said the CNAME "loses to the projection on the
    read path", which is backwards and is corrected here.** Phase
    6's decision 7 puts an operator's record above a binding's
    name above a lease's, decision 7 of this phase says that
    precedence "lives on the read path", and a CNAME is an
    operator's record: so the CNAME **wins** and the projection is
    not answered, exactly as a static A record at the same name
    already wins. The other reading was available in the code --
    an address-only test for "does an operator hold this label"
    would have let the projection through and left the operator's
    alias answering nothing -- and it is the silent drop this
    project's own premises start from, which is why the read path
    now asks whether the name holds *any* record. Asserted on the
    read path, with no sweep and no restart.
19. `_acme-challenge.example` and `_acme-challenge.host.example`
    are accepted as record names; the same string is refused as a
    client-supplied option 12 hostname and as a binding's
    hostname, with the existing refusal tests for an underscore
    in a client name passing unchanged. **The binding's half was
    not a refusal before this step and nothing said so**: a
    binding's hostname went through the three rules every name in
    the store gets and no more, on the stated grounds that the
    stricter grammar "belongs with the zones that publish it",
    so `kettle_1` was accepted, stored, and then skipped by the
    read that publishes it. That is a name an operator configured
    that no query is ever answered from, which is the failure
    this plan is arranged against, so the validator the zones now
    have is applied there and the refusal names the rule. A
    zone's suffix takes the same rule, for the reason decision 8
    now gives.
20. A forwarded name and every name beneath it reach the stub
    upstream; a sibling in the same zone does not, and gets an
    authoritative NXDOMAIN with the zone's SOA; a forward row for
    a name outside the network's zones is refused on the write
    path; and a name forwarded in one network is **not**
    forwarded in the other, with the stub recording nothing for
    it. **Two things are added to this item where it was
    written.** A row whose name *is* a zone's suffix is refused
    too, for the reason decision 10 now gives, and the refusal
    names the zone. And the name with the same first label under a
    different parent -- `_acme-challenge.<host>.<zone>` against a
    row at `_acme-challenge.<zone>` -- is asserted as *not*
    forwarded, because that is the case decision 10 was first
    written claiming a row would cover and the one a reader of the
    configuration assumes.
21. A query for the zone's apex NS answers `ns.<suffix>`
    authoritatively and an A query for that name answers the
    arrival interface's address. The rig's apex-NS case compares
    the NS record rather than asserting a divergence, and keeps a
    divergence assertion for the address record, because 7a-a
    measured the reference answering NXDOMAIN for the name its own
    apex NS gives.
22. Killing the DNS server's socket stops the daemon with an
    error naming the interface and the network, proved in 7a-h
    against a real run; an ordinary shutdown is still graceful
    and still silent. **7a-h adds when, which this item did not
    ask and a reader of it would have assumed.** The error reaches
    the daemon on the next read of the dead socket, not at the
    moment it dies: in the lab the process was still running sixty
    seconds after `ss --kill` destroyed both UDP sockets and
    stopped one second after the next query. Decision 12 now
    carries the bound.
23. 7a-h's lab served a network carrying the LAN's full option
    set, at least 64 reservations, three CNAMEs, a TXT record, an
    `_acme-challenge` forward override and reverse answers, with
    a second network configured differently throughout, and the
    store read per query for a chased CNAME is recorded against
    phase 6's 5025 and 2113.
24. Both lab deployments are recorded by identifier with their
    kernel and dnsmasq package versions, both were torn down, and
    the execution notes say so.
25. No fact about an option's value, a record type or the forward
    override is stated differently in `docs/dhcpv4.md`,
    `docs/dns.md`, `docs/binding-store.md`,
    `docs/control-api.md` and the master plan.
26. `docs/dns.md`'s limits table has lost its apex-NS row and its
    dead-socket row, narrowed its record-type row to what is
    still missing, and corrected its sentence about underscores
    in a record name -- four changes, not four additions.
27. `docs/releasing.md` no longer says nothing here can run yet,
    the master plan's *Future work* entry on the GitHub side says
    which parts are done and which are outstanding, and the
    Execution prose no longer says there is still no remote.
    `grep -rn "no remote\|does not exist\|cannot run yet"` over
    the tree returns nothing that is false, and issue #6 is
    reported on with the six files it did not name, and not closed.
28. The master plan's Execution table carries 7a and 7b, phase
    6's `Merged` cell names `2ad0f29 (#7)` and
    `homelab-deployments-lfs 3b94326 (!13)`, and the phase 7
    sketch paragraph says the operator's own network runs bind9
    and isc-dhcp-server rather than implying dnsmasq.

## Back brief

Before any step runs, the implementing session should confirm:

1. **The split, and the name.** Phase 7 becomes 7a here and 7b in
   a new repository called `skep`. Both were chosen in this
   session on 2026-11-30; this is the record of it rather than a
   question.
2. **The lab is deployed twice, by two steps.** 7a-a and 7a-h
   each deploy `linux-bridge-lab-debian-13.yml` on `sfcbr` and
   tear it down. That is two deployments of a real lab on the
   operator's own cluster, and a plan step describing a live
   action is still a step that asks before it runs it.
3. **Gate before 7a-d.** 7a-a's measurements (vi) and (x) decide
   whether decision 6's chase and decision 8's split survive.
   The management session reads those rows and either confirms
   decision 6 or rewrites it, in a commit, before 7a-d's brief is
   sent. This is the gate the template asks for on a step that is
   cheap to propose and expensive to redo.
4. **Whether the apex NS belongs in this phase at all.** It is
   the one item here that the LAN's own configuration does not
   strictly demand, because Pi-hole forwards to bind rather than
   delegating to it, and a forwarder does not ask for NS. It is
   included because twelve zones on a server with no apex NS is a
   divergence waiting for the first resolver that does ask. If
   the operator would rather it waited, decision 11 and step
   7a-e's third part come out and the `docs/dns.md` row stays.
5. **Whether 7a should carry the identity-to-scope mapping after
   all.** This plan defers it to 7b on the grounds that it wants
   a real authentik configuration in front of it. The cost is
   that 7b will have to come back into this repository for
   library work mid-phase. If the operator would rather pay that
   cost here, it is a step of its own and this plan grows a
   tenth row.

## Execution notes

**2026-11-30, AEDT. The back brief was answered before any step
ran.** Both lab deployments are approved; the split and the name
`skep` are a record rather than a question; the gate before 7a-d
stands; the apex NS stays in; and the identity-to-scope mapping
stays with 7b.

**2026-11-30, AEDT. Step 7a-a: the reference implementation is
measured for everything this phase ships, before any of it is
built.** Deployment `lbrlab-lan-1796014252`, from
`playbooks/linux-bridge-lab-debian-13.yml`, on dnsmasq
2.91-1+deb13u2 and kernel `6.12.118+deb13-amd64`, Debian 13.8 --
the fourth deployment of that playbook and the first on which
`bind9-dnsutils` and `strace` came from the role's own package
list rather than being installed by hand, which is the fix
experiment 7 left behind. Phase 6's lab did not survive: no
`lbrlab-*` instance and no namespace of that name existed on
`sfcbr`, so this step deployed its own and measured rather than
assumed. All ten measurements were taken and none came back
unmeasured. Twenty-two rows are in `docs/provenance.md` and
experiment 9 is in the lab repository's
`docs/linux-bridge-lab.md`, with forty-one packet captures
retained outside both repositories beside their digests, their
fifty-one server and stub logs, and the three harness scripts.
Twelve of those captures are byte-identical empty files, and they
are empty for two different reasons. Ten are uplink captures,
where emptiness is not a defect but the measurement: an empty
uplink capture is how "nothing left the box" was recorded, and
for the forwarding measurements a recording stub's empty log is
the other half of it. The other two are the runs where dnsmasq
refused the configuration and never started, so nothing was
captured because nothing ran.
The lab was torn down and its absence confirmed.

Five decisions met evidence that did not match them, which is what
taking the measurements first was for.

Decision 5 was **contradicted in its premise**: the reference does
not split a long option per RFC 3396. It refuses the configuration
above 255 octets of value and does not start, which is what this
plan chose, and between that limit and the room left in a reply it
accepts the value, logs `no space left in packet` and sends the
reply without the option. So the narrowing is only against the
second limit, and the divergence the corpus has to record is the
silent drop rather than the refusal. Definition of done item 13 is
corrected where it was written.

Decision 10 was **contradicted twice**, both times in its
reasoning rather than its rule. It claimed a row covers
`_acme-challenge.<host>.<zone>`; that name is not beneath
`_acme-challenge.<zone>` and the reference answers it from the
zone, so no row short of one per host matches it -- and the same is
true of the `type forward` zone this phase replaces. And it
justified refusing a row outside the network's zones on the
grounds that such a row changes nothing, where the reference
accepts one and sends that name to the resolver the row names. The
refusal stays on a narrower reason.

Decision 11 was **half contradicted**. The NS record compares: a
declared zone's apex NS, and its SOA's MNAME and RNAME, all follow
the configured server name -- which also refines phase 6's
`dns-authoritative-zone-soa-fields`, whose MNAME claim was true of
one configuration and is not the rule. But the reference answers
NXDOMAIN for the name its own apex NS gives, so its delegation is
lame and teneral's address record for `ns.<suffix>` is an
improvement rather than a comparison. Definition of done item 21
now asks the rig for one of each.

Decision 6 -- the gate -- is **confirmed on both halves**, which is
the result 7a-d's brief was waiting for. The reference chases
within the names it holds, to any depth, in one answer with `aa`
set and with or without recursion requested; and it stops at a
target it does not hold and returns the alias alone with NOERROR,
not NXDOMAIN and not forwarded, with a willing upstream configured
and the stubs' logs empty. Two details are narrowings rather than
matches and now say so: the reference has no small bound, chasing
thirteen hops into a fourteen-record answer, and it never answers
a looping chase because a configured loop stops it starting at all.

Decision 8 -- the other gate -- is **confirmed on the record-name
half and diverges on the hostname half**. An underscore is
accepted in any label of a configured record name, for every type
measured. It is also accepted from a client in option 12, echoed
back, written to the lease file and published in the zone forward
and reverse, with nothing in the log about it. The split stands on
RFC 1123 section 2.1, as teneral choosing the specification rather
than matching the reference.

One finding changes what a later step has to prove rather than
what it builds, and it is the largest thing this step found. **The
reference's per-name forward override does not work inside a
declared authoritative zone at all**: the same override that beat a
merely-local domain was not consulted when the suffix was declared
a zone, and the name answered with an authoritative NXDOMAIN and
its SOA while both stubs stayed silent. A teneral zone is a
declared zone, so this phase's forward override has no reference
behaviour to compare against in teneral's own shape. 7a-e's stub
upstream and its record of exactly which names were asked is
therefore the whole of the evidence for that feature, not a
convenience, and the management session reading that list against
what was configured is the only check there is.

Two smaller measurements that 7a-c needs and did not have. A
configured option's position is the configuration's own order
reversed and is not a property of the code -- configuring options 3
and 6 moves option 15 from tenth to eighth and puts the two
configured values after it -- so the order teneral emits is a
choice it has to make and document rather than one to read off the
reference. And option 119 is compressed, with pointer offsets
counted from the start of the option's value, which makes the
LAN's two search domains twenty octets where writing them out
costs thirty-one.

One deviation in getting there. The playbook needed `PYTHONPATH`
pointed at the `client-python` checkout, exactly as phase 6
recorded: `shakenfist_client` lives only in a pipx venv that
`/usr/bin/python3` cannot see. That is now a two-phase recurrence
and belongs in the lab repository's own notes rather than in each
phase's execution record.

**2026-11-30, AEDT. Step 7a-b: the store holds a network's DHCP
option values.** Migration `0013_dhcp_options.sql` takes the schema
to 13 with one `STRICT` table keyed `(network, code)`, the `CHECK`
the step table spells, and no index beside the key. The value is
parsed on the write path according to its code, canonicalised, and
refused with a sentence naming the code where it could not be
encoded; `DhcpOptionCode`, `DhcpOptionValue` and `ClasslessRoute`
are the types a front-end reads it back as, so the grammar is
written once rather than once per consumer.

Three things are worth recording because they are choices rather
than transcription.

**The write is one method, not two.** The step table asks for "a
write, a remove and a per-network read", and the resource has one
changeable part, so `set_dhcp_option` takes `expected:
Option<&Cursor>`: nothing is a compare-and-set against the code not
being configured, and a position is a compare-and-set against the
value still being at it. That keeps `docs/control-api.md`'s rule
that no change to an existing resource is unconditional, which a
plain upsert would have broken, and it avoids the window a
remove-and-write would leave -- a network answering the derived
router for a code an operator had configured. The read is the
collection alone, which is the only question a front-end asks of
this table.

**The length bound is the uncompressed one.** Decision 5 is
corrected where it was written, with the asymmetry that decides it
and the one-directional obligation 7a-c inherits.

**The commit reaches into `teneral-api` and `teneral`, which the
compiler demanded rather than the plan**, exactly as the equivalent
step in phase 6 did and for the same reason: `proto.rs` and
`resource.rs` match the store's `EventKind` exhaustively with no
default arm, and a store event cannot reach the wire without a
resource kind and a state to carry it. So the resource kind, the
`DhcpOption` message, the `DhcpOptionCode` wire enum, the
converters and the watch's `--kind` value land here; the operations
stay in 7a-g where the step table puts them, and
`docs/control-api.md` says so in the same sentence shape phase 6
used for a zone. `ARCHITECTURE.md`'s claim that "the store holds no
option of any kind today" is corrected here too, because it became
false the moment the migration landed. `docs/binding-store.md` is
left to 7a-i, which the step table assigns it to.

**2026-11-30, AEDT. Step 7a-c: the options a household's own routers
need are encoded and served.** Codes 4, 42 and 44 share one encoder,
because RFC 2132 sections 3.6, 8.3 and 8.5 say the same thing about
their own code in nearly the same words and the three differ in what
the addresses are *for* and in nothing the wire can see. Code 119 is
RFC 3397 section 2's list of RFC 1035 names, compressed. Code 121 is
RFC 3442 section 2's destination descriptor, with only the significant
octets of the destination and a default route of five octets. A
configured value for code 3 or 6 replaces the derived one where the
derived option already sits, so `ServerFacts`'s own sentence about its
address being "the server identifier, the router and the nameserver"
is now conditional on two of the three. `encode` is still infallible
and every value is encoded before it reaches it, with its length byte
computed where the width of the field is known -- the arrangement
`ClientName` and `DomainName` already had.

**The option order is a choice, and this step's row said it was
measured.** Both halves are corrected above. What 7a-a measured is
that the reference's order for a configured option is its own
command line reversed, so there is no fact there to read off and
teneral has no configuration order to reverse. The order chosen is:
every derived option exactly where it was measured, option 15 tenth
and the client's name last; a configured value for code 3 or 6 in the
place the derived option occupies, because the position is measured
and the value is not; and the five codes with no derived value after
option 15 in ascending code order, which is what the store's key
already yields and needs no second rule. RFC 2131 specifies no order
at all and a client reads an options area by code. The differential
rig therefore compares the order for a reply carrying one configured
option -- where the two implementations agree, both putting it
eleventh -- and asserts it as a divergence for a reply carrying
several, which is the one case where they cannot agree.

**The reply-size question is settled as a defect this phase does not
fix, and it is recorded in the risks rather than in a code comment.**
Decision 5 now carries the three findings it rests on: RFC 2131
obliges no server to honour the client's stated maximum -- its only
server-side rule about option 57 is that a reply MUST NOT carry one --
RFC 2132 section 9.10's minimum legal value is the 576 octets a client
already has to accept, and teneral does not read the option at all.
Definition of done item 14 is rewritten against numbers that mean
something: 412 octets for a household's whole option set against the
548 a client must accept, 2,386 for the worst case, and the capacity
an answer reserves equal to the length it encodes to. That last
replaced `LARGEST_OPTIONS_BYTES` with a per-answer computation, which
is both a better reservation and a second statement of the option set
that a test holds the encoder to -- the drift a worst-case constant
was there to absorb rather than to notice.

**Option 119 is compressed, and matches the reference byte for byte on
every shape it was measured in**: two names sharing a suffix in twenty
octets, three sharing at two depths in twenty-four, two sharing their
last two labels in twelve, and two sharing nothing written out in full
with no pointer between them -- the root being neither pointed at nor
registered to be. The obligation 7a-b left behind is asserted in the
direction it was written: what this writes for a value the store
accepted is no longer than `DhcpOptionValue::encoded_len`, and for a
household's search list it is eleven octets shorter.

**A configured value this layer will not write costs the option and
not the answer, and says so.** The drop is the right ruling -- a panic
is a cluster-wide outage and a reply that fails entirely is worse than
one option short -- but it was silent, which is the failure this plan's
own premises start with and the one decision 5 criticises the
reference for committing with a log line. There is now a note for it
beside the one an inbound option whose value would not decode already
gets, carrying the code and what about the value could not be carried,
threaded out of the encoding step to the answer's own notes and logged
once per reply. No row the store wrote can produce one, and the
variant says so: it reports a value that reached the column some other
way, which is exactly when somebody needs a line to find.

Two smaller things. The wire layer gained a `NetworkFacts` beside
`ServerFacts` -- what an operator wrote, against what the interface was
observed to hold -- which replaced the `domain` parameter rather than
adding an eighth: the two are read together on every answer that
describes a configuration, and an answer built from one network's zones
and another's options is one nobody could reconstruct. And
`BindingStore::dhcp_options`'s own comment said the wire order was
"measured rather than chosen", which 7a-b wrote under the premise this
step corrected; it now says which part is which.

Six differential cases, each citing 7a-a's rows: one per new code
alone, comparing the order as well as the bytes, and one for all seven
together, where `option-codes` is the declared divergence and every
option's own octets are compared. `make test` passes 536 tests across
fourteen suites, against 509 at the end of 7a-b; `make lint` and
`pre-commit run --all-files` are clean.

**2026-11-30, AEDT. Step 7a-d: a zone answers the types a real one
holds.** Migration `0014_record_types.sql` takes the schema to 14 by
rebuilding `static_record` -- SQLite can rename, add and drop, and
cannot alter a CHECK, so the widening is the twelve-step procedure
written out: the table under another name, every row copied with its
columns named rather than taken positionally, the old table dropped,
the new one renamed into its place, and `static_record_by_rdata`
recreated because the drop took it. It runs inside the applier's
transaction, which is what makes the moment between the drop and the
rename unobservable. A dedicated test applies 0001-0013 with the
engine, puts two networks' records in, opens through this build, and
asserts the rows came through with their `cursor_seq` and `written_by`,
that the index is back by name, that the three types go in and a
fourth does not, and that the foreign key to `network` survived.

The canonical rdata for each type. An address record's is the dotted
quad, unchanged. A CNAME's is its target through the record-name
validator: lowered, trailing dot removed, underscore allowed, and
deliberately not required to be inside any of the network's zones,
because a target outside them is the case a chase stops at. A TXT's is
RFC 1035 section 5.1's presentation form of its character-strings --
each quoted, separated by one space, with `\` and `"` the two escapes
-- so `hello`, `"hello"` and `  hello  ` are one record and
`"one" "two"` is one record holding two strings where `"one two"` is
one holding a space. A string over 255 octets is refused naming the
bound, a record with no string at all is refused, and a control
character anywhere is refused rather than escaped: admitting RFC 1035's
`\DDD` would admit octet sequences a `String` cannot hold, so the value
would not survive being read back, and a newline in a record is how one
log line becomes two.

**Canonicalising the data turned out to be a hole and not a formality.**
`create_static_record` canonicalised the record's *name* and took the
`RecordData` as given, which was sound while the only data was an
address that cannot be spelled two ways. It is not sound for a name or
a list of strings: `RecordData::Cname("PRINTER.LAN.")` and a 256-octet
character-string are both representable, the type is public, and
`rdata` is a component of the primary key -- so one configured record
could have become two rows, or a row no answer could be built from. The
write path now renders and reparses, which is where an operator is
standing to be told, and the read path canonicalises the same way so a
caller finds the row with the spelling it typed.

**The zone-suffix decision is decision 8's third category and it takes
the hostname's rule.** The reasoning is recorded there in full: a
suffix is appended to a one-label host name to make the name teneral
publishes, RFC 1123 section 2.1 restricts a host name entire rather
than its first label, so an underscored suffix would make every host
name that zone publishes a name that cannot be a host name -- the
refusal the strict rule exists for, reintroduced one label further out.
Nothing in the LAN's twelve zones needs one, and the configuration that
looked as though it did is a forward override here rather than a zone.
Two further callers were re-pointed deliberately: a domain search
list's names take the host rule (RFC 3397 carries them as host names),
and the *read* canonicalisation a query name goes through takes the
record rule, without which a query for `_acme-challenge.<zone>` would
have been answered as a name nothing holds and the relaxation undone on
the way out. The `LIKE` patterns in `ZONE_FOR_NAME` and the
record-side comparison beside it were checked rather than assumed:
both build the *pattern* from a zone suffix, which the host rule keeps
free of `_` and `%`, and a record name with an underscore is only ever
the value being matched, where a wildcard means nothing. Their comment
said no operand could hold a wildcard and now says which side and why.
**The second review round added comparisons that put a forwarded name
on the pattern side, where that reasoning does not hold**: that
grammar is the one the underscore was relaxed for, so those statements
escape it, and their comment says the escape is what makes them mean
what the others mean rather than being belt and braces. A test writes
the name an unescaped pattern would have wrongly matched.

**Phase 6's prediction of this change is rewritten rather than left
standing.** `canonicalise_dns_name`'s comment said the narrow character
rule was right "because the only record type this store holds is a
host's address" and that "the day a record type that needs an
underscore arrives, the rule relaxes in the same change as the type".
That day is this commit, so the paragraph now says what the split is,
why the wire format's own rules stay shared while the character rule is
passed in, and that the prediction is spent.

The collision rule is enforced in `create_static_record`, in both
directions and for a second alias as well, with a refusal citing RFC
1034 section 3.6.2 and naming the type already held. The projection
case is the read path's, and **done item 18 had it backwards**: it is
corrected where it was written, along with item 15's "exactly as 7a-a
measured the reference" and item 19's claim that a binding's hostname
was already refused.

The chase is bounded at eight hops, inside one network's zones, through
the network-scoped probe -- which is what makes a target in the other
network's zone a target this network does not hold, so the alias comes
back alone exactly as it does for a public target. A loop answers with
the chain up to the name that closes it, and both the cut and the loop
are logged, because they are the only two places where a configured
record is not fully answered and a log line is the only way an operator
finds out. A record the store accepted that the wire cannot carry gets
an error variant of its own and a SERVFAIL with a sentence, rather than
being left out of an answer silently.

`NameAnswer` now carries the records rather than the addresses, with
`addresses()` the address view for the DHCPv4 front-end and the reverse
probe. That is what let the precedence stay written once: a label an
operator took with an alias or a text record is a label a client is not
told it holds, and the note the DHCPv4 side writes for a name it will
not echo now says which records hold it instead of printing "at "
with nothing after it.

Five differential cases, each citing 7a-a's rows: the chase to an
address, the chase that stops at a target not held, two character-
strings in one record, an underscore in a record name answered
unrewritten, and the thirteen-hop chain -- which is the divergence
case, declaring `answer-count` and `answer-records` divergent so that
moving the bound fails it. The rig gained a reading of TXT rdata as its
character-strings rather than as hex, because "which strings and how
many" is what a text-record case asserts and hex compares that
correctly while telling a reader nothing. `make test` passes 555 tests
across fourteen suites, against 536 at the end of 7a-c; `make lint` and
`pre-commit run --all-files` are clean. `docs/dns.md`'s four rows and
`AGENTS.md`'s note on the split validator are 7a-i's, where the step
table puts them, so the limits table still says an address record is
the only type a query can be answered for.

**2026-11-30, AEDT. Step 7a-e: one name leaves the zone, and the zone
names its server.** Migration `0015_forward_names.sql` takes the schema
to 15 with one `STRICT` table keyed `(network, name, address)`, the two
address CHECKs every address column here carries, no port column and no
index beside the key -- the whole of `0010_zones.sql`'s reasoning above
`upstream_resolver`, applied one name further in. The address is in the
key rather than beside it because one name sent to two resolvers is two
places to ask and not two exceptions, which is also what the catalog
has to be careful about: it groups the rows by name and builds one
forwarder from all of a name's rows, where a loop over the rows would
have left the name reaching only the resolver with the highest address.

**The write path refuses two names, and the second is a refusal this
plan did not ask for.** A name inside none of the network's zones is
refused on decision 10's narrowed reason. A name that *is* one of the
zones is refused too: it passes the first test, since an apex is inside
its zone, and it would cover the zone entire -- every record an
operator configured in it unanswerable, with nothing saying so.
Decision 10 now carries both, and the second has a structural payoff
worth having: with it in place a forwarded name is strictly deeper than
the suffix of the zone it sits in, so it cannot collide with a zone's
catalog entry.

**The longest match is hickory's own routing and not a matcher.** A
forwarder is registered at each forwarded name, and `Catalog::find`
walks labels off a query name until it finds an entry -- so the deepest
configured name covering a query is the entry it reaches first, a
sibling never reaches one, and `_acme-challenge.<host>.<zone>` never
reaches a row at `_acme-challenge.<zone>` because a label walk from
that query does not pass through it. That is the same mechanism a zone
inside a zone already uses. No match reaches no forwarder at all, so
phase 6's authoritative denial is not merely unchanged, it is
untouched: there is no code on that path.

**What the tests assert, and why they are the whole of the evidence.**
Decision 9 records that the reference cannot do this in the
configuration teneral is in, so there is no comparing case for it and
the corpus has none; `upstream.rs`'s own documentation says so where a
reader will look for it, and the one part that *is* measured -- the
label boundary -- cites its row. Five tests in `teneral-dns`, each
asserting from the stub's record of what it was asked rather than from
an absent answer:
`a_forwarded_name_and_every_name_beneath_it_leave_the_box_and_nothing_else_does`
(the configured name and a name beneath it leave; a sibling, the
same-first-label name under a different parent, and a name the zone
holds do not; a name outside every zone is still REFUSED, because this
network has no upstream resolvers at all and the exception rides on
nothing; and the stub's list is asserted by *equality* with the two
names, so a third name leaving fails it);
`a_name_forwarded_in_one_network_is_not_forwarded_in_the_other` (two
networks publishing one suffix, the row in one only, a stub each --
beta is given the other stub as an ordinary upstream resolver so that
its denial cannot be mistaken for having nowhere to send, and
`asked_nothing()` on beta's stub is the assertion the whole phase's
isolation risk comes down to);
`a_name_that_merely_ends_in_a_forwarded_names_labels_is_not_forwarded`;
`one_name_forwarded_to_two_resolvers_reaches_both_of_them`; and
`a_reverse_zones_apex_answers_no_ns_where_a_forward_zones_does`.

**The apex NS is one derived record and the reverse zones deliberately
have none.** `ns.<suffix>` at the apex, and that name answers an address
at the arrival interface's address -- which the catalog now takes as a
parameter beside the prefix, because `Prefix::new` clears the host bits
by design and the two are different facts. The store's answer wins at
`ns.<suffix>` where there is one, which is the precedence every other
name in the zone has; the apex's own NS is not overridable and cannot
be, the store holding no NS type. Both reverse apexes keep answering
SOA and NS with nothing, and that is a decision rather than an
omission: there is no configured suffix to derive a name from, a name
borrowed from one of the network's forward zones would be a claim
nobody made, and an NS there would put an authority record in every
reverse denial -- where the empty authority section is a measured
comparison.

Three smaller findings. **The apex SOA answer was logging a warning on
every query**: the library asks a successful SOA answer's handler for
the NS at its origin, and the NODATA it used to get produced an
`ns_lookup errored` line. It now carries the NS in its authority
section, which is the shape the reference was measured emitting, so a
phase 6 test's counts move from `(1, 1, 0, 0)` to `(1, 1, 1, 0)`.
**The SOA's MNAME is deliberately not changed to match the NS.** The
reference builds both from one configured name; here the SOA names the
apex and the NS names `ns.` in front of it. Nothing consumes MNAME --
no transfer, no secondary, no notify -- the SOA's shape is itself a
measured comparison, and `docs/dns.md`'s paragraph about it belongs to
7a-i, so aligning them would be a change to a comparison for no
consumer's benefit. It is written down where the record is derived
rather than left to be noticed. And
**`the_records_a_table_rebuild_found_are_the_records_it_left` was
pinned to version 13**: it was written as `SCHEMA_VERSION - 1`,
which was right while 7a-d's rebuild was the last migration and would
have quietly made the test apply the rebuild itself and then assert
that opening the database changed nothing.

**The `docs/dns.md` contradiction between this row and 7a-i's is
resolved in 7a-i's favour**, and both rows now say so; the reasoning is
in this row. `docs/dns.md` is untouched here, as 7a-d left it. Four
things 7a-i inherits from this step: the apex-NS row *goes* rather than
being updated, the catalog's reading list and the answer table gain the
forwarded name, the bound that a forwarded name added after the daemon
started has no handler until the daemon restarts -- the same bound the
zone list and the resolver list already have and which that page
already documents for both -- and the sentence enumerating what the
startup line names, which now also names the forwarded names.

**The startup line names them, which is where an operator finds out
about that bound.** The daemon reads the rows once more than the
catalog does, purely to say what it started with: a row written while
the daemon is running does nothing until it restarts, and the one way
to tell a daemon that knows about a row from one that does not is to be
told. The list is named rather than counted, as the zones are, because
these are the names that leave the box; it is printed empty rather than
omitted, so "none" is distinguishable from an older daemon; and the
daemon's own test asserts that part of the line. `ARCHITECTURE.md` is
corrected here, because its sentence "an authoritative NXDOMAIN for a
name inside a
zone that nothing holds" became false rather than incomplete.
`docs/binding-store.md` is left to 7a-i with `dhcp_option`, as 7a-b
left it.

The commit reaches `teneral-api` and `teneral` for 7a-b's reason and no
further: the event kind is matched exhaustively, so the resource kind,
the `ForwardName` message, the converters and the watch's `--kind`
value land here while the operations stay in 7a-g, and
`docs/control-api.md` says so in the sentence 7a-b wrote. `make test`
passes 567 tests across fourteen suites and 33 rig cases, against 555
and 31 at the end of 7a-d; `make lint` and `pre-commit run --all-files` are
clean.

### 7a-f: noticing a dead DNS socket

**The `docs/dns.md` contradiction between this row and 7a-i's is
resolved in 7a-i's favour**, as 7a-e's was, and both rows now say so.
`docs/dns.md` is untouched here. What 7a-i inherits from this step:
the limits-table row "Noticing that a DNS socket has died" *goes*, and
so does the sentence in it offering the authoritative-answer counter as
the field signal, because the counter stops being the only signal. The
module comment in `teneral/src/dns.rs` gains a section on a server that
stops by itself, which the page's *Stopping* prose should agree with.

**Each interface is now two servers, one per socket.** The library's
wait ends only when every socket a server owns has ended, so one server
holding both a UDP socket and a TCP listener would leave a dead UDP
socket unnoticed while the listener lived. The two share one catalog
and one set of counters through a clonable handler. A server that ends
without a stop having been requested is a failure whether the library
reports an error or an ordinary return, and it stops the daemon with a
message naming the transport, the interface and the network. The tests
end a loopback server from outside rather than killing a real socket,
and are bounded by a timeout so that a missed failure fails instead of
hanging. `make test` passes 569 tests across fourteen suites and 33 rig
cases, against 567 and 33.

### 7a-g: the control API and the debugging client

**2026-11-30, AEDT. The two new resources are reachable, nine
operations of them, and the placeholder two steps left in
`docs/control-api.md` is replaced rather than amended.** Field numbers
82-86 for the DHCP options and 89-92 for the forwarded names, each
group with the gap the schema's own convention leaves after one, and
the content blobs' reservation moves from 82 onwards to 96 onwards.
The capability classification is `read` for the four reads and `write`
for the five writes, which is what the row said it would be; the
counts in `authz.rs` move from `(22, 19, 1, 5)` to `(26, 24, 1, 5)`
and the operations that name a network from 38 to 47.

**A configured option value has a create and an update although the
store has one method for both, and that is the one shape decision
here.** `set_dhcp_option` takes `expected: Option<&Cursor>` -- 7a-b's
own note explains why -- and the two obvious wire shapes are one
operation carrying an optional cursor, or two carrying none and one.
The second was chosen: a single `set` would have made this the only
place in the schema where a missing position is not a refusal, where
`expected()` refuses an absent cursor for every other write on the
wire, and a client that forgot the field would be asking for a
different operation rather than being told it had left something out.
The two map onto the store's one method exactly -- `None` is the
compare-and-set against the code not being configured, `Some` against
the value still being where it was read -- so nothing about the
store's reasoning is lost. The reasoning is written where the messages
are declared, because that is where the next reader will ask.

**Two single-row reads were added to the store's read handle, and two
comments that said they did not belong there are corrected.**
`dhcp_option(network, code)` and `forward_name(network, name,
address)`: the `ops` functions already existed, serving the
compare-and-set inside each write, and `ops::forward_name`'s own
comment said "it is not on the store's trait: what a front-end asks of
this table is the whole collection". That was true until a `get`
operation existed. The alternative -- filtering the collection inside
the handler -- was rejected because it would have been a shape phase 6
does not use, in the layer whose handlers are documented as
translations that decide nothing, and because a refusal needs an
honest `None` rather than an empty filter. The trait's own
documentation now says what asks: not a front-end, which still reads
the whole collection once per reply or per catalog, but an operator
reading back the row they are about to change, which is where the
position a change is made against comes from. `check-store-trait.sh`
covers both, proved by removing `network` from one of them and
watching it fail. The two arms of
`the_message_a_read_answers_with_is_the_message_an_event_carries` that
read through the collection now read through the single read, which is
the read the `get` operation uses.

**The record operations' validation had already widened, in 7a-d, and
what was missing was the proof over the wire.** `record_data_from_wire`
accepts all three types since that step, because the compiler demanded
it there, and `docs/control-api.md`'s static-record section was
rewritten there too. So the row's "changes the existing record
operations' validation" describes a change that had already happened;
this step adds the test that holds it --
`a_record_operation_accepts_every_type_a_zone_publishes_and_refuses_a_collision`
-- which writes one record of each type over the socket, reads each
back by the spelling it typed and asserts the canonical spelling came
back, and then asserts the collision rule in both directions and for a
second alias, an unset type, and a character-string over its bound.

**A refusal test per operation, and it is the existing two lists that
carry it.** The nine operations are in `every_scoped_request`, so the
scope test walks them for a credential scoped to the other network and
the count it asserts against `named_network` moves with them; the
forwarded names went into `every_name_read` and `every_name_write`,
and the option values into two lists of their own, because a
configured option is not a name -- what it carries is an address, a
search list or a route. The capability test walks all four lists, so
each new operation is also refused to a credential holding everything
except the one capability it needs. Three new tests in
`teneral-api/tests/resources.rs` cover the rest per network: the
option value configured, conflicting, changing from a stale position,
changing from the right one, refused for a route with host bits set,
refused for a code nobody set, absent for a code with no row, and
removed in one network while the other keeps its own; and the
forwarded name configured in one network, *not found* in the other
although both publish the suffix, a second resolver as a second row,
the same pair twice as a conflict, and both write-path refusals.

**The watch needed nothing: both kinds, their messages, their
converters and the `--kind` values landed in 7a-b and 7a-e**, because
the store's `EventKind` is matched with no default arm. What was wrong
was `docs/control-api.md`'s enumeration of the kinds a watch may ask
for, which named nine of the ten -- a claim that had become false
rather than incomplete, so it is corrected here. `ARCHITECTURE.md` is
corrected twice for the same reason: its "eight resources the store
holds" became false the moment these operations existed, and its
sentence that the front-end reading the configured options "arrives
next" became false in 7a-c. 7a-i's row says to check that page rather
than edit it, so leaving either would have left nobody to fix them.
`docs/binding-store.md` is untouched, as 7a-b and 7a-e left it; 7a-i
now also inherits the two single-row reads to document there.

**The restart bound is documented at the operation and not enforced at
the write, and that is a judgement worth recording.** A `forward_name`
row written while the daemon is running has no handler until the
daemon restarts, which is the bound a zone and a resolver already
have. It is stated three times where an operator will meet it: in the
message's own comment in the schema, in
`create-forward-name --help` and its removal's, and in
`docs/control-api.md`'s section for the resource, in bold. What was
considered and not done is having the daemon say it per write. The
control plane would have to state a fact about the DNS front-end's
catalog lifecycle from a crate that does not depend on it, the
confirmation message has no field to carry a note and is empty of
fields by design, and the same sentence would be owed to a zone and a
resolver, which this step does not own. The signal that does exist is
7a-e's startup line, which names the forwarded names the daemon
started with and prints an empty list rather than omitting it.

**One test had to move because the schema grew into the number it
depended on.**
`an_operation_that_would_write_a_projected_record_is_refused_as_unknown`
hand-writes a protobuf field where no operation exists, and it used
field 82, which is now `list_dhcp_options` -- so it failed, correctly,
by being answered with a collection. It now uses 96 and asserts that
the schema still holds 96 onwards, so the next step to grow into it is
told by a named assertion rather than by a confusing pass.

`make test` passes 573 tests across fourteen suites and 33 rig cases,
against 569 and 33 at the end of 7a-f; `make lint` and
`pre-commit run --all-files` are clean, including `check-api-docs.sh`
over 56 operations in both directions.

### 7a-h: the lab, serving a replica

**2026-11-30, AEDT. A replica of the household LAN was served in the
lab, configured with the debugging client and nothing else, and every
measurement this step was asked for was taken.** Deployment
`lbrlab-home-1796027687`, from
`playbooks/linux-bridge-lab-debian-13.yml`, kernel
`6.12.118+deb13-amd64` on Debian 13.8, with dnsmasq-base 2.91-1+deb13u2,
bind9-dnsutils 1:9.20.30-1~deb13u1, isc-dhcp-client 4.4.3-P1-8, busybox
1:1.37.0-6+b9, tcpdump 4.99.5-2, strace 6.13+ds-1 and CPython 3.13.5 --
the fifth deployment of that playbook and the second of this phase. No
dnsmasq ran at any point: the package versions are recorded because the
deployment is, not because the reference was consulted. The lab was torn
down and its absence confirmed with `sf-client instance list` and
`sf-client namespace list`. Experiment 10 is in the lab repository's
`docs/linux-bridge-lab.md`, with nine captures and fourteen logs and
harness scripts outside both repositories at
`~/lab-captures/lbrlab-home-1796027687-exp10/` beside their digests.

**This step changed no code.** `make test` was therefore not re-run and
the counts stand at 7a-g's 573 tests across fourteen suites and 33 rig
cases. What it changed is this file and the lab repository's experiment
log; `pre-commit run --all-files` is clean.

**One finding, and it is about the processor rather than the software.**
The instance landed on a Ryzen 5 3600 where phase 6's lab was an i9-12900,
and the static-record figure is 3054 queries a second here against that
lab's 5025. Every throughput number below was therefore re-measured on
this host for the shapes phase 6 had already measured, so that the chase
is compared against same-hardware figures rather than against a faster
machine's. The shape ratios reproduce across the two: an in-zone miss is
0.46 of the static figure here and 0.44 there, a reservation's name 0.84
against 0.83.

**The replica, and where it is not faithful.** Network `lan` on `gw-n1`
carries all seven option values -- router `10.0.0.3` and
domain-name-server `10.0.0.8`, neither of them the serving interface's
`10.0.0.1`; time-server, ntp-server and netbios-name-server at that same
resolver; a domain search of `home.stillhq.com,stillhq.com`; and a
default route `0,0.0.0.0,10.0.0.3` -- a zone at `home.stillhq.com` with
six address records, three aliases of which one points outside every zone
the network publishes, three text records of which one sits at an
underscored name and one holds two character-strings, a forward override
at `_acme-challenge.home.stillhq.com` pointing at a recording stub, and
**sixty-five reservations**. Network `guest` on `gw-n2` publishes the same
suffix with its own TTL, its own addresses behind the same names, an
alias pointing somewhere else, an hour's lease rather than twelve, client
names refused rather than accepted, an ordinary upstream resolver, no
forwarded name and **no configured option at all**. Four parts of the
replica are not faithful and each is a property of the lab rather than a
narrowing:

- **The addresses are the lab's `10.0.0.0/24`, not the household's
  `192.168.1.0/24`.** The playbook gives both bridges `10.0.0.1/24` on
  purpose, a reservation has to be inside the serving interface's prefix,
  and renumbering a bridge would delete the overlapping-address condition
  the lab exists to measure. The roles are preserved in the last octet:
  the router is `.3` and the resolver `.8`, as they are in the
  configuration replicated, and neither is the server.
- **Eighteen names in the zone, not a hundred and seventy-five.** What a
  record type and a chase cost is per query and is measured; a larger
  table is the same read.
- **One zone, not twelve.** The forwarded name, the apex NS and the chase
  are per-zone behaviours; twelve zones would measure catalog size, which
  this phase does not change.
- **The upstream is a recording stub on a loopback address, not a public
  resolver.** That is the evidential basis of the forwarding result rather
  than a shortcut: the stub writes down what it was asked.

**A client received the whole option set and three decoders agree about
it.** The crafted probe -- an `AF_PACKET` client that prints every option
occurrence of a reply in wire order with its hex, so a split value would
be visible as one -- got seventeen options in the ACK, with option 3 at
`10.0.0.3`, option 6 at `10.0.0.8` and option 54 at `10.0.0.1`, which is
the whole point of the phase in one reply. Option 119 is **twenty octets
and compressed**, `04 68 6f 6d 65 07 73 74 69 6c 6c 68 71 03 63 6f 6d 00
c0 05`, where writing both names out would cost thirty-one; option 121 is
**five octets**, `00 0a 00 00 03`, one length octet of zero, no
destination octets and four of router, which is done item 10 proved end to
end. ISC `dhclient` 4.4.3 decoded both from the wire into its lease file
-- `option domain-search "home.stillhq.com.", "stillhq.com.";` and
`option rfc3442-classless-static-routes 0,10,0,0,3;` -- and `tcpdump`
decoded 121 as `(default:10.0.0.3)`. The ACK is 373 octets of DHCP
message, the OFFER 357, against the 548 RFC 2131 section 2 obliges a
client to accept. `busybox udhcpc` took a pool address with the same
reply. The same probe in `guest` got **eleven** options: the derived
`10.0.0.1` for both codes, none of the five others, the hour's lease, and
no echo of the name it asked to be called. One daemon, two bridges holding
one address, and not one value crossed between them.

**`dig` showed the chase, the types, the apex and the denial.** Twenty-nine
queries, the whole transcript beside the captures. A one-hop chase returns
the alias and the address in one answer with `aa` set; a two-hop chase the
same one record longer; a target outside the network's zones returns the
alias alone with NOERROR, not NXDOMAIN and not forwarded. `+norecurse`
changes nothing, and asking for the CNAME type returns the alias without
chasing. Text records came back as one string, as two, and at an
underscored name. The apex answers NS `ns.home.stillhq.com` and that name
answers A `10.0.0.1` -- the half of decision 11 the reference does not do,
since 7a-a measured dnsmasq answering NXDOMAIN for the name in its own
apex NS -- and the SOA answer carries the NS in its authority section. PTR
answers come from the records and from the reservations alike, and the
address a client held a lease on answered with the reservation's name
rather than the client's, which is phase 6's precedence seen from outside.

**The chase's bound bites at eight records and says so in the log.** A
chain of ten aliases was written *while the daemon was running*, which the
records being read per query is what allows. The fourth hop walks seven
aliases and the address at the end of them, eight records, complete; the
first hop cannot reach the address in eight and returns the chain so far
with NOERROR and a log line naming the network, the zone, the alias, the
target and the hop count.

**The stub's record is exactly three names, and the other network's stub
was asked nothing.** `_acme-challenge.home.stillhq.com` and the two names
beneath it were answered from upstream with the stub's recognisable TTL of
111, `ra` set and `aa` clear. Four names a reader of the configuration
might expect to be forwarded were not, each with an authoritative NXDOMAIN
carrying the zone's SOA: a sibling, the same first label under a different
parent (`_acme-challenge.cam1.<zone>`, which is the case decision 10 was
first written claiming a row would cover), a name merely ending in the
same labels, and -- REFUSED rather than denied -- a name outside every
zone, because this network has no upstream resolvers at all and the
exception rides on nothing. The stub `lan` forwards to logged those three
names and nothing else; the stub `guest` holds as an ordinary upstream
resolver, willing and configured, **logged nothing at all**, and the
uplink capture has no frames in it. The same name in `guest`, which
publishes the same suffix, is denied authoritatively. That list read
against what was configured is the whole of the evidence for this feature,
as decision 9 says it has to be, and it comes out exact.

The daemon's three DNS counters partition every query that reached a
socket -- 25 answered authoritatively, 3 forwarded, 1 refused, against the
29 `dig` asked -- and both cross-network counters were zero at the end of
the experiment, after 287,085 answers.

**Decision 6's cost is measured and the decision now carries it.** One
worker, window 32: static record 3054, one-hop chase 3085, two-hop chase
2838, a chase cut at the bound of eight 1817, in-zone miss 1440. The
worst case the bound permits is cheaper than the authoritative NXDOMAIN
phase 6 shipped, which is the form that argument should take.

**The socket kill worked and told us when, which decision 12 did not
say.** `ss -K -uan "sport = :53 and src 10.0.0.1"` destroys the UDP
sockets from outside the process: the socket stays open, keeps its
address and **loses its interface binding**, so the server answers nothing
while looking almost right in `ss`. The daemon did not notice. It was
still running sixty seconds later with nothing sent to it, and stopped one
second after the next query -- `error receiving message on udp_socket
(error=Software caused connection abort (os error 103))`, then "the UDP
server DNS was served on for gw-n2 in the network guest failed: unexpected
close of UDP socket", then the daemon's own stopping line, then "stopped".
The message names the transport, the interface and the network, which is
what the decision asked for; the delivery is at the next read, which it did
not. Decision 12 and done item 22 now carry the bound and the reasoning
for leaving it. An ordinary `SIGTERM` is unchanged: "stopping on SIGTERM",
"stopped", and nothing about a socket. Two smaller notes on the tooling are
in the lab repository's gotchas: `ss -K` needs `-a` to match a server's
socket at all, so the invocation without it looks like a kill that left its
target alive, and its filter language cannot name an interface, so one
invocation destroys both sockets holding one address and the daemon reports
whichever its own read reached first.

**Done items this step proves, against a running daemon rather than a
test**: 8 (the lab was configured with the client and nothing else), 9
(the option bytes, against a capture), 10 (a default route in five
octets), 11 (a configured code 3 against a derived one, in two networks at
once), 15 and 16 (the chase, its bound, a target not held, and two
networks' own answers), 17's round trip of one and two character-strings,
19's accepted record name with an underscore, 20 (the forwarded name, the
names beneath it, the sibling, the same-first-label name, and nothing in
the other network), 21 (the apex NS and an address for it), 22 (the socket
kill, with the qualification above), 23 and 24. **What it could not
prove**: every item whose subject is a refusal on the write path or a
value the store will not hold -- 12, 13, 17's over-long string, 18, 19's
hostname half and 20's two write-path refusals -- because a lab measures
what a daemon answers and a refusal is asserted where the operator is
standing; those are the test suite's, and they pass there. Items 1 to 7,
14, 25 to 28 are the management session's.

**One aside that is not this phase's business and is worth writing
down.** The crafted probe sends a client identifier and `dhclient` sends
none, so one hardware address arrived as two identities: the probe's lease
on the reserved address was held by `client-id:01:fa:16:3e:…` and
`dhclient` matched the same `mac:` reservation and was refused the address
with the lease that held it named. A reservation keyed on a hardware
address does not cover both identities at once while a lease is live.
Taking the lease away with `revoke-lease` was what let the second client
have it. That is phase 4's identity model behaving as designed, met from
outside for the first time.

### 7a-i: documentation and fold-back

**2026-11-30, AEDT. The pages say what the software does, and the
stale claims were ten in six files.** This step changed no code. Four
things in its row were wrong when it ran and are corrected here rather
than in the row's text, which stays as the record of what was asked.

**The count.** The survey said three pre-repository claims, this row said
two and then three, and issue #6 names two files. A search of the tree
found ten live claims in six files: `docs/releasing.md`'s "Nothing here
can run yet"; five in the master plan, which are the Execution prose
saying there is still no remote, the phase 2 summary's "a repository
that does not exist", the *In this repository* paragraph saying there
is no `origin`, the one saying review tracking is not set up, and the
*Future work* entry on the GitHub side; the `prune-reviews.yml` row of
`docs/development.md`, which said its GitHub-side configuration did not
exist yet where the paragraph below it said the workflow had run and
pushed; the comment in `.vscode/review-scope.toml` saying the exported
configuration did not exist; and the same review-tracking sentence in
`PLAN-TEMPLATE.md` and in `PUSH-AUDIT.md`. The two files issue #6 names
were already correct: phase 6's documentation step rewrote both. Phase 1
and 2's plan files say "there is no remote" and are not corrected, being
the record of what was true when those phases shipped.

The *Future work* entry on the GitHub side was checked against GitHub
rather than copied from the survey, and the outcome is more specific
than "set up" or "not": a `review-marks` environment exists and has no
deployment-branch policy, so the step that matters about it is not met;
no ruleset exists, so neither the merge queue nor the App and key are
owed yet; there is no `release` environment and no tag ruleset; and no
tag has been pushed, so the release workflow has never run.

**`ARCHITECTURE.md` was not accurate and needed two more edits.** 7a-b,
7a-e and 7a-g corrected it, and this step's check found two sentences
those did not reach: the DHCPv4 paragraph still said every option was
derived and none was configurable, and the DNS paragraph still said the
front-end answered address queries only. The shape did not change, and
the component inventory and the data flow are as they were; two
descriptions of what a component serves were out of date.

**A fourth stale claim, in `docs/binding-store.md`, was not among the
ten.** Its *Known gaps* said a binding's hostname was not held to the
label grammar on the way in, which 7a-d made false -- a binding's
hostname goes through the single-label validator -- and its prose about
the record type being only the address record was false too. Both are
corrected in the page.

**`AGENTS.md` gains one bullet.** The split validator is three entry
points over two label grammars rather than two validators: a record's or
a forwarded name's owner name, which allows an underscore; a host name
of several labels, for a zone suffix or a search entry; and a single
label, for a client's or a binding's. Nothing else there changed, and
what was left out is every other thing this phase learned, each of which
an agent can read from the code or from `docs/`.

**The master plan's phase 7 row and sketch were already split in the
planning commit** and were verified and left alone. Its *Future work*
gains the RFC 3396 split declined, the unbounded total size of a reply
with its three findings and what a fix would need, options 249 and 150,
the record types still missing, the identity-to-scope mapping 7b needs
from these libraries, a Done entry for what 7a measured, and rewrites
of the entries on the dead DNS socket, the option table, the record
types and packaging.

**2026-11-30, AEDT. A flaky integration test, found after the last step
and fixed in the test rather than in the daemon.**
`serves_dns_for_the_network_that_claimed_the_interface` failed about one
full `make test` run in three, always the same way: the DNS front-end's
startup line missing from a daemon whose store line and `serving on`
line were both there, and always under the whole suite -- never in five
runs of that test alone. The mechanism is the order the daemon says
things in. `announce` logs `serving on` before either front-end starts,
so that line is the first of the startup lines rather than the last, and
the test waited for it and then read the file while the daemon was still
writing. The window is everything `dns::start` does -- the attachment,
the network, its zones, its resolvers and its forwarded names read from
the store, the interface facts, the catalog, and four socket operations
-- which is nothing on an idle machine and is long enough under sixteen
test threads and a parallel build.

Confirmed by widening that window rather than by inference: a 500ms
sleep at the top of `dns::start` fails the unfixed test on every run,
in isolation, with output byte-identical to the intermittent failure,
and the fixed test passes on every run with the sleep still in and
takes the delay in its elapsed time.

Nothing in the daemon is at fault and nothing about it changed. A
front-end that cannot start is a refusal that says why and exits
non-zero, which the two interface-unclaimed tests hold; a daemon that
has said `serving on` has genuinely bound the control socket, which is
what the stale-socket test reads it for. What was wrong was the test
taking one line as a signal for another's arrival. The harness gained
`Daemon::wait_until_said`, `wait_until_serving` is now that wait for the
control plane's own line, and the DNS test waits for `serving DNS on
lo`, which is also what makes its query reach a bound socket. Both
methods carry the ordering, so the next front-end test has it where it
will be read.

### The first review round

The automated reviewer raised twelve items on the pull request:
two to fix, three to document, four to consider and three
informational. All nine actionable items were taken, each being a
refusal, a one-line change, a comment or a test rather than a
behaviour this phase had decided against.

The two `fix` items are the same shape and are recorded against
the decisions they belong to: an invariant checked on one write
path and not on the write path that can undo it. Decisions 7 and
10 carry the correction. Sweeping that class found a third
instance the review did not name -- `delete_zone` refused a zone
with records inside it and not one with forwarded names inside it
-- so the round fixed four write paths rather than the two
reported.

Six mutations were run to prove the new guards are load-bearing,
each on a copy with the file restored afterwards, and each killed
the test named for it: the two mirror refusals on `create_zone`,
the apex refusal in `require_no_alias_collision`, the
forwarded-name refusal in `delete_zone`, the startup line's dedup,
and the wire layer's own destination refusal, which the new
agreement test walks against the store's across every prefix
length from 0 to 32.

Two things the round found that the review had understated. No
test anywhere issued an `ANY` query, so the guard that stops a
chase for an explicit alias and for `ANY`, the `ANY` arm of
`records_at` and the apex's fall-through were all unasserted; two
tests now cover them. And
the watch buffer's count needed no derivation after all -- the
test already asserts that the daemon's first read happened before
the window's writes landed, so a number too small fails there
rather than passing with the window untested. The comment says
that instead of carrying the arithmetic it had wrong.

### The second review round

Twelve items again, on the first round's head: one to fix, two to
document, six to consider and three informational. The `fix`
item was the third pair of a class the first round swept two
thirds of -- a forwarded name shadowing a static record -- and
one `consider` item was the subtree half of a pair the first
round did fix, so the round was answered by doing the whole
matrix rather than the two reported cases. Decision 10 carries
the correction. Four refusals became six, reading one statement
between them, and `delete_zone`'s two refusals now ask about the
rows no deeper zone still covers, which is the read path's own
rule rather than any suffix match.

Three things worth recording beyond the items.

The review's example for the subtree case was unreachable as
written: it used `host._acme-challenge.lan` as a zone suffix, and
a suffix takes the host grammar, which has no underscore. The
general case is real and is what the fix and its test use.

The first attempt at that fix refused the wrong direction -- a
forwarded name *beneath* the new suffix rather than above it --
which would have made a zone published above an existing
exception impossible to write. Nothing in the suite caught it
except the new test's own expectation, so a test for the
direction that must stay accepted was added beside it.

The new comparisons put a forwarded name on a `LIKE` pattern,
where the first round's reasoning about wildcards does not hold,
so they escape the underscore. The zone-suffix bound the round
also added is stated in the store and held to by a test in the
front-end, which is what stops a third derived name longer than
`hostmaster.` making the number quietly not enough.

### The third review round

Twelve items on the second round's head: one to fix, one to
document, five to consider and five informational. None of them
was about code either earlier round added -- every one was about
the original change -- and the `fix` item was a class neither
round had looked at. The first two swept the collisions an
*operator* can cause by the order they write rows in. This one is
the collision a **client** can cause: on a network that accepts
client names, option 12 carrying `ns` projects `ns.<suffix>` on to
the client's own address, under the name the zone publishes as its
name server, so a resolver that followed the delegation would
reach the client. Everything about it is reachable from an
unauthenticated DHCPv4 packet.

The fix is in the store and not in the front-end that derives the
name, which is the part worth recording. A projected name is
answered forwards by `published_name` and backwards by
`published_address`, and the second is the first asked from the
other side rather than a second rule -- the property the store's
own page calls structural. A front-end that discarded the lease's
answer at that one name would have closed the forward half and
left the reverse handing the client `ns.lan` as the PTR for its
address, which is the half that reaches an access-control list.
So the reservation is in `client_name_holder`, where both
directions pass through, and it covers a binding's hostname as
well as a lease's: the two labels a zone derives a name from,
`ns` and `hostmaster`, are published for nobody.

It is a reservation at the read and not a refusal at the write,
which is the rule the whole precedence already follows: a lease's
name arrives in a packet and cannot be answered with an error, a
binding's would be an operator refused a legal label, and a
network's first zone is usually published after its bindings are
written. The row keeps the name that was asked for, and the
DHCPv4 note now says which of the two reasons a client was given
none, so an operator is not sent looking for a collision that is
not there.

The labels moved into the store with it, which made decision 10's
eleven octets derivable rather than written down:
`DERIVED_NAME_OCTETS` is now computed from `DERIVED_LABELS`, so a
third derived name reserves its label and widens the room a zone
suffix must leave in one edit. The store test that pins the
arithmetic to eleven is what would notice a change to the
expression.

One `consider` item in the same place was taken with it, because
the precedence at that name was all-or-nothing: a text record at
`ns.<suffix>` took the name and left an address query answering
NODATA while the apex went on naming it -- the lame delegation the
derived record exists to avoid, caused by a record that was not
about addresses at all. The derived address now joins an answer
that holds no address. An alias there is the one shape left alone:
RFC 1034 section 3.6.2 allows nothing beside a CNAME, so adding an
address would publish a node no resolver should be sent to. That
leaves a teneral zone whose `ns.<suffix>` is an alias as a
configuration RFC 2181 section 10.3 forbids an NS record to point
at, answered as written and documented rather than corrected;
refusing it is an API behaviour change and is in the master plan's
*Future work*.

Two things the review could not refuse at all are documented
instead. A forwarded name, and a zone published at `ns.<suffix>`,
each take that name through the catalog's own walk, and neither
write path can compare against a derived name because it is not a
row. The same is true one step out: a forwarded name at any label
a binding or a lease would project takes that name before a store
read happens, which is the forwarded half of the collision the
record case already had a paragraph for.

The remaining three `consider` items were each a one-liner in code
this change added. The migration applier now runs
`PRAGMA foreign_key_check` over a populated database, which is the
guard `0014`'s comment asked a future author to remember: the
check reports nothing for an empty child table even when its
parent is gone, so the test populates every table carrying a
foreign key and asserts it did, and a table added later without a
row fails there rather than quietly going uncovered.
`wait_for_failure` moved out of the DHCPv4 module, both front-ends
awaiting it. And `forward_name`'s single-row read answers nothing
held for a name no row could carry, as the other single-row reads
do, rather than refusing it.

### The fourth review round, answered elsewhere

A fourth automated review arrived on 2026-12-01 at 01:38Z -- after
the last commit this phase pushed, at 01:27Z, and before the merge at
09:50Z -- and nothing in this phase answered it. Three rounds are
therefore not all of them, which is what the section above would
otherwise imply.

Its six action items are dispositioned in the namespace datapath
phase, which is where they were found: each is recorded in the
master plan's *Future work* with its verdict, the one false
sentence it reported in `docs/dhcpv4.md` is fixed there, and the two
that are real work are filed as issues #45 and #46. Nothing in it was a defect in
what this phase shipped; the one finding with a consequence worth
acting on is a forwarded name inside a zone published under
`in-addr.arpa`, which is reachable by an operator and not by a
client, needs a configuration nobody has asked for, and is half
older than this phase.
