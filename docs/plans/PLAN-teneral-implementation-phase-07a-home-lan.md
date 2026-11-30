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

**Three stale claims, none of them new.** `docs/releasing.md`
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
`docs/development.md` and `AGENTS.md` and no others, so the class
is five files wide and the issue sees two of them. This phase
corrects the three it found, in 7a-i, and comments on the issue
with them rather than closing it, because the two it does name
are a documentation sweep that is nothing to do with a home LAN.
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
instances of the same code, and the reference implementation does
it. Teneral will not, and this is a deliberate narrowing with a
cost.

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
out in full, and 5 of classless route, so the bound is nowhere
near. `LARGEST_OPTIONS_BYTES` grows to
account for seven more options at their refused maximum, and the
definition of done asserts the computed capacity against a
worst-case answer rather than trusting the constant.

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
**Step 7a-a measures what the reference does before this is
built**, as phase 6 learned to, and if the reference does not
chase, the decision is rewritten against the measurement rather
than defended.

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

### 10. The override is matched by exact name, and by suffix only
where the operator writes the suffix

`_acme-challenge.home.stillhq.com` wants its whole subtree
forwarded: the challenge record is written at
`_acme-challenge.<host>.home.stillhq.com` for a host
certificate, not only at the zone's own apex. So a row matches
the name and every name beneath it, which is what `type forward`
on a zone means and what the reference's `server=/name/` does.

The precedence is: the longest matching `forward_name` row wins;
if none matches, the zone answers authoritatively. A row whose
name is not inside any of the network's zones is refused on the
write path, because forwarding a name the network was never
authoritative for is what the network's upstream resolvers
already do, and a row that changes nothing is a row an operator
believes is doing something.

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

### 12. A dead DNS socket is fatal, as a dead DHCPv4 socket is

One task and one cancellation handle per served network, so that
the first socket to fail stops the daemon with an error naming
the interface and the network. The asymmetry `docs/dns.md`
records -- DHCPv4 fatal, DNS silent -- is not a design and the
row says so. A daemon that keeps leasing addresses while naming
itself as a resolver it no longer runs is the precise failure
this front-end exists to prevent.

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
| 7a-c | high | opus | none | Encode and serve the options. `teneral-dhcp/src/wire/answer.rs`: read `encode` at `:572` and `ServerFacts` at `:160` first, including the doc comment at `:183` saying the address "is also the server identifier, the router and the nameserver", which is the sentence this step makes conditional. Add encoders for codes 4, 42 and 44 (RFC 2132 sections 3.6, 8.3 and 8.5 -- a list of addresses, four octets each, length a multiple of four), 119 (RFC 3397 section 2, with the compression question answered by 7a-a measurement (iii) rather than chosen) and 121 (RFC 3442 section 2: one prefix-length octet, then only the significant octets of the destination, then four octets of router; a prefix length of 0 contributes no destination octets, which is the LAN's default route and the case most likely to be got wrong). Mirror the existing `push_address`/`push_text` helpers and their round-trip tests. Configured values override the derived option 3 and 6 per decision 2; everything else stays derived, and options 1, 28 and the timers are not configurable. **The option order is measured, from 7a-a measurements (i) and (ii), and is not yours to choose** -- phase 5 put option 15 tenth for this reason and `docs/dhcpv4.md:152` records why. `encode` stays infallible: the store refused anything unwritable, and the capacity constant `LARGEST_OPTIONS_BYTES` grows to cover the new options at their maximum, with a test asserting a worst-case answer does not reallocate rather than asserting the constant's value. Differential cases in `teneral/tests/differential/`, citing the `docs/provenance.md` rows 7a-a wrote, for each new option alone and for the LAN's full set together. Commit subject: "Serve the options a LAN's own routers need." |
| 7a-d | high | opus | none | CNAME and TXT records, and the name shape they need. Three places in one commit, which is what `docs/dns.md`'s limits table says adding a record type costs: the store's constraint, its record type, and the front-end's answer. (1) A migration `0014_record_types.sql` widening `static_record`'s `CHECK (type IN ('a'))` to `('a', 'cname', 'txt')` -- SQLite cannot alter a CHECK, so this is the table rebuild the migration writes out explicitly, forward-only like every other migration here. (2) The canonical rdata for each: a CNAME's is a canonical domain name, a TXT's is its character-strings, each at most 255 octets per RFC 1035 section 3.3, canonically rendered so equality stays sound -- the `rdata` column is a primary-key component and `0010_zones.sql`'s comment above it explains what that demands. (3) **Decision 8's split of the name validator**: `canonical_dns_name` at `teneral-store/src/ops.rs:325` becomes two functions, one for a record name allowing an underscore in any label (RFC 2181 section 11), one for a hostname that does not (RFC 1123 section 2.1), with every existing caller re-pointed deliberately -- the client-supplied option 12 name and a binding's hostname keep the strict rule and their refusal tests must pass unchanged. (4) **Decision 7's collision rule** on the write path, both directions, with the projection case asserted on the read path instead. (5) `teneral-dns`: answer CNAME and TXT, and chase a CNAME per decision 6 as 7a-a measured it -- within the network's own zones, bounded at eight hops, stopping at a target that is not ours. (6) `teneral/src/cli.rs:583` documents the record type as "`a`, which is the only one a zone publishes"; that sentence and the surrounding help text change here. Two-network tests throughout: the same alias in two networks pointing at different targets, each answered from its own. Differential cases citing 7a-a's rows (vi), (vii) and (x). Commit subject: "Answer the types a real zone holds." |
| 7a-e | high | opus | none | The forward override and the apex NS. (1) A migration `0015_forward_names.sql`: `forward_name (network, name, address)` per decisions 9 and 10, with `cursor_seq` and `written_by`, the network leading the key, the name canonical per 7a-d's record-name validator, the address carrying the two CHECK constraints every address column in this schema carries, and no port column -- `0010_zones.sql`'s comment on `upstream_resolver`'s missing port explains the precedent. Refuse on the write path a name not inside any of the network's zones. (2) `teneral-dns`: the longest matching row wins and sends the query to that row's addresses; no match leaves phase 6's authoritative denial exactly as it is. **This is the one change in this phase that lets a name inside our own zone leave the box, so it is the one to test hardest**: a stub upstream that records what it was asked, per phase 6's pattern, binding a distinct loopback address on port 53 because an upstream is keyed `(network, address)` with no port column; assertions that the configured name and a name beneath it leave, that a sibling does not, and that **a name configured in one network does not leave in the other** -- two networks, same zone suffix, override in one only. Read phase 6's `teneral-dns/src/upstream.rs` and its tests before starting, since the per-network forwarder and its unshared cache are the structure this hangs off. (3) The apex NS per decision 11: `ns.<suffix>` at the apex, with an A record for that name at the arrival interface's address, derived like the SOA. `teneral-dns/src/reverse.rs:118` and `:328` already match `SOA | NS` at the origin and are where the reverse zone's half goes. Replace the rig's divergence assertion for the apex NS with a comparison, and update the row in `docs/dns.md`'s limits table rather than deleting it. Commit subject: "Forward one name, and name the zone's server." |
| 7a-f | medium | sonnet | none | Notice a dead DNS socket, per decision 12. `docs/dns.md`'s limits table row "Noticing that a DNS socket has died" states the problem and the shape of the fix: the library reports a dead socket only to whoever awaits the server, so this needs a task and a cancellation handle per served network. Read `teneral/src/dns.rs` for how the servers are started and `teneral/src/dhcp.rs` for what the DHCPv4 side does when its socket fails, which is the behaviour to match -- fatal, with an error naming the interface and the network. The daemon's shutdown path must still be graceful for the ordinary case; what changes is that an unexpected server exit becomes an error rather than a value nobody reads until the daemon stops. Delete the limits-table row and the sentence in `docs/dns.md` that offers the authoritative-answer counter as the field signal for this, since it stops being the only signal. Commit subject: "Stop when the DNS server stops." |
| 7a-g | high | opus | none | The control API and the debugging client. Operations over the two new resources -- `dhcp_option` from 7a-b and `forward_name` from 7a-e -- following exactly the shape phase 6 used for zones, records and upstreams: read `teneral-api/proto/teneral.v1.proto` and `docs/control-api.md` together, because `scripts/check-api-docs.sh` asserts every operation is documented and every documented operation exists, and it will fail the commit for either half. The widened record types from 7a-d change the existing record operations' validation rather than adding operations. Capabilities unchanged: these are per-network resources, so `read`/`write`/`watch` over the token's scope, with a refusal test per operation for a token scoped to another network -- the pattern phase 4 established and the only thing that makes the scope real. Widen `teneral/src/client.rs` and `teneral/src/cli.rs` to reach every new operation; the existing test that names every operation in the schema rather than counting subcommands is what proves it, so that test is the one to extend. Watch events for both new resources, with the event kinds following the existing naming. Commit subject: "Reach the new resources over the API." |
| 7a-h | high | opus | none | The lab, serving a replica. Deploy `playbooks/linux-bridge-lab-debian-13.yml` again, record the deployment identifier with its kernel and package versions, and run **teneral** on it configured as a replica of `192.168.1.0/24`: option 3 at a router that is not the server, option 6 at a resolver that is not the server, options 4, 42 and 44 at that resolver, option 119 with two search domains, option 121 with a default route; a zone with A records, at least three CNAMEs including one pointing outside the zone, a TXT record, an `_acme-challenge` forward override pointing at a stub upstream, reverse answers, and **at least 64 reservations**, which is the LAN's real count and the difference between a population and an example. Configure all of it with the debugging client and nothing else, as phase 6's lab was, and keep the second network configured differently throughout so every result is also an isolation result. Measure: a client receiving the full option set and a capture proving the bytes; `dig` showing the CNAME chase, the TXT, the apex NS and an authoritative denial for a sibling of the forwarded name; the stub upstream's record of exactly which names reached it; and the store read per query for a chased CNAME against phase 6's figures of 5025 and 2113 queries a second, which is the number decision 6's cost should be argued from. Then **kill the DNS server's socket from outside and confirm the daemon stops**, which is 7a-f's only end-to-end proof. Tear the lab down and say so. Where the replica cannot be made faithful, say which part and why rather than narrowing the claim quietly. Commit subject: "Serve a replica of the LAN in the lab." |
| 7a-i | medium | sonnet | none | Documentation and fold-back. No front-end code. (1) `docs/dhcpv4.md`: the option table at `:141` gains five rows and two of its existing rows become conditional; the paragraph at `:152` about measured order needs the new positions; a section on configuring an option value, what each code's value looks like, and the two refusals -- an unencodable value and one over 255 octets with decision 5's reasoning. (2) `docs/dns.md`: CNAME and TXT with the chase rule and its bound, the forward override with the isolation argument and the test that holds it, the apex NS; and in the limits table, **four rows change rather than being appended to** -- "Any record type but an address record" narrows to what is still missing (SRV, MX, and AAAA for a different reason), "An apex NS record" goes, "Noticing that a DNS socket has died" goes, and the record-name sentence about underscores is corrected. (3) `docs/binding-store.md`: the two new resources. (4) `ARCHITECTURE.md`: only if the shape changed -- it did not, so check and say so rather than editing. (5) `AGENTS.md`: only conventions that changed, which is the split name validator and nothing else; every line there costs context on every task. (6) `docs/provenance.md`: 7a-a's rows are already there, so this is a consistency read rather than a write. (7) **Fold back into the master plan**: phase 7's row becomes 7a and 7b, the sketch paragraph is rewritten against what the survey found -- the reference implementation on the operator's own network being bind9 and isc-dhcp-server rather than dnsmasq, which is the load-bearing correction -- the *Future work* entries this phase closes or rewrites, and new entries written in full rather than named: the RFC 3396 split declined in decision 5, options 249 and 150 and why they were excluded, SRV and the record types still missing, the identity-to-scope mapping 7b needs from these libraries, and the two stale pre-repository claims this phase corrected with a note that issue #6 names two files and there were four. (8) Correct the three pre-repository claims the survey found stale: `docs/releasing.md`'s "Nothing here can run yet", the master plan's *Future work* entry on the GitHub side, and the master plan's Execution prose saying phases 2, 3 and 4 landed without a pull request "because there is still no remote", which was true when written and is a tense error now. Commit subject: "Document what a home LAN needs." |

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
   than against the builder's inputs, and each position in the
   option order cites a `docs/provenance.md` row from 7a-a.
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
    the length; no value is ever split across option instances,
    and the differential corpus records the divergence from the
    reference per 7a-a measurement (v) rather than omitting it.
14. `Answer::encode` is still infallible -- it returns `Vec<u8>`
    and not a `Result` -- and a worst-case answer carrying every
    configurable option at its refused maximum does not exceed
    the capacity `LARGEST_OPTIONS_BYTES` reserves, asserted by a
    test that builds that answer rather than by reading the
    constant.
15. A CNAME is answered and chased exactly as 7a-a measured the
    reference, with the chase bounded at eight hops, a
    configured loop answering with what it gathered, and a target
    outside the network's zones answered with the CNAME alone.
    The test name says which of those three it pins.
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
    each with a refusal citing RFC 1034 section 3.6.2; and a
    CNAME at a name a binding projects loses to the projection on
    the read path, with no sweep and no restart.
19. `_acme-challenge.example` and `_acme-challenge.host.example`
    are accepted as record names; the same string is refused as a
    client-supplied option 12 hostname and as a binding's
    hostname, with the existing refusal tests for an underscore
    in a client name passing unchanged.
20. A forwarded name and every name beneath it reach the stub
    upstream; a sibling in the same zone does not, and gets an
    authoritative NXDOMAIN with the zone's SOA; a forward row for
    a name outside the network's zones is refused on the write
    path; and a name forwarded in one network is **not**
    forwarded in the other, with the stub recording nothing for
    it.
21. A query for the zone's apex NS answers `ns.<suffix>`
    authoritatively, an A query for that name answers the arrival
    interface's address, and the rig's apex-NS case compares
    rather than asserting a divergence.
22. Killing the DNS server's socket stops the daemon with an
    error naming the interface and the network, proved in 7a-h
    against a real run; an ordinary shutdown is still graceful
    and still silent.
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
    commented with the three files it did not name.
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
