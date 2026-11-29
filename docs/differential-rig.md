# The differential rig

Teneral's bytes beside a real dnsmasq's, case by case, from a corpus
of exchanges captured in a lab. It speaks two protocols: a case is a
DHCPv4 exchange or a DNS one, and says which, and the harness refuses
a case naming a protocol nothing in this repository answers.

The rig exists because of a licence. dnsmasq is GPL-2/3 and teneral
is Apache-2.0, so dnsmasq's source may be read to work out *what* to
build and never copied from. For the behaviour the RFCs specify that
costs nothing: the RFC is the better source anyway. For the behaviour
no RFC specifies -- tag-matching precedence, the `dhcp-range` mode
keywords, the hosts-file quirks, the lease-file format, which denials
carry an authority section and which queries never leave the box --
the only
lawful way to learn what dnsmasq does is to run it and record what it
did. The recording is the citation, and this rig is where the
recordings live. See [the provenance record](provenance.md), which
every case names a row of.

## The rig must not run dnsmasq

Not in CI, not in a container, not on a developer's machine. A
measurement is only worth citing if it was taken in a known
configuration on a known kernel with known versions, written up, and
kept -- which is what a lab deploy gives and a test container does
not. A dnsmasq started by `cargo test`
would produce numbers nobody could reproduce or defend, and would
make the suite depend on a GPL binary being installed. So the corpus
is captured bytes, taken in the lab, and the rig compares against
those bytes offline, with no network and no privilege.

No lab is kept alive between phases, because a lab kept alive is a lab
that drifts. It is deployed from one command by
`playbooks/linux-bridge-lab-debian-13.yml` in the private
`homelab-deployments-lfs` repository: two overlapping networks, four
clients and a real dnsmasq. **A phase that needs a measurement
redeploys that playbook rather than inventing a rig of its own**,
captures what it needs, and adds the measurements it takes to the
provenance record as rows. There is no second rig to write.

A redeployment is not the same lab, and the write-up says so: the
rows citing experiments 2 to 5 were taken on one deployment, those
citing experiment 6 on another, and every `dns-` row -- experiments 7
and 8 -- on a third, each with its own dnsmasq package version and its
own kernel. Where a later deployment reproduced a configuration an
earlier one had used -- the same range and the same lease time on
`gw-n1` -- the write-up says that too, because it is what lets a case
captured on one deployment be compared with a measurement taken on
another. [provenance.md](provenance.md) scopes each row to the
deployment it came from, and two rows sharing a package version and a
kernel but not a deployment are two deployments rather than two runs
on one.

## How a captured pair gets into the corpus lawfully

A fixture is bytes observed coming out of a running program. It is
never a transcription from anybody's source, never a frame somebody
assembled by hand from an RFC and labelled as observed, and never an
expected reply written to make a test pass. That rule is the whole
value of the corpus: a case asserts that something *was seen to
happen*.

1. Deploy the lab from the playbook, and record the versions -- the
   dnsmasq build, the distribution, the kernel, the client program --
   and the configuration dnsmasq was given.
2. Capture on the bridge the exchange crosses, with `tcpdump -i
   <bridge> -w <file>.pcap port 67 or port 68` (or 53, for DNS), while
   the client does the thing being measured.
3. Keep the pcap outside this repository and record its `sha256`. A
   pcap is not an artifact a reviewer can read, and the handful of
   frames that matter are better carried as text.
4. Extract the frames that make up one exchange, one file each, as
   hex text in the format below, with the annotations that make them
   readable.
5. Write `case.toml` beside them, naming the provenance rows the
   bytes are evidence for and the configuration the capture was taken
   against. Add the row to the provenance record in the same commit if
   it is not already there; the harness fails a case that names a row
   which does not exist.
6. Write up the run in the lab document, so the `write_up` field
   points at a command and its verbatim output.

Nothing in that sequence is a reading of dnsmasq's source, and
nothing in it should be, including its documentation text.

### A crafted request, and why it does not break the rule

The rule above is about the **reply**: that is the measurement, and it
has to be bytes a running program was seen to emit. A **request** may
be crafted, and for some of what the corpus has to record it must be,
because no real client sends an `hlen` of zero or a `chaddr` of all
zeroes on purpose and no client command will do it on request.

What keeps a crafted request honest is that it is still a frame that
really crossed the wire: a script builds it octet by octet, sends it
on the bridge from inside a client endpoint, and the capture records
it alongside whatever answered. So the case's `client` field names the
script rather than a client program, the write-up holds the script's
own output -- the probe's name and the payload it sent, in hex -- and
the exchange is as real as any other. What is forbidden is inventing a
reply, or inventing a request and *labelling* it as a client's.

## The corpus

One directory per exchange, under
`teneral/tests/differential/corpus/`, named for what it is:

```
corpus/
  dhcpv4-discover-offer-dhclient/
    case.toml          the metadata, below
    request.hex        the captured request, one frame
    response.hex       the captured reply, one frame
  dns-local-name-answered-authoritatively/
    case.toml
    query.hex          the captured query, one DNS message
    reply.hex          the captured reply, likewise
```

The two fixtures are named for what they hold, and what they hold
depends on the protocol: a DHCPv4 fixture is a whole Ethernet frame
and a DNS fixture is the DNS message carried inside one. See *The
fixture format* below for why they differ, and `protocol` in
`case.toml` for what says which a directory holds.

A case whose capture recorded **no reply** has no `response.hex`, and
that absence is a measurement rather than an omission: "the reference
implementation did not answer this" is a behaviour, and a corpus that
could not record one would have to leave it out. `response` and
`capture.response_bytes` are then both absent, together; one without
the other fails.

A directory with no `case.toml` is a failure rather than something
the harness skips: bytes with no metadata name no provenance row, so
there is nothing to say what they are evidence of.

### `case.toml`

```toml
summary = "one line: what this exchange is"

# Which protocol these bytes are of, by the name a subject registers
# under. The harness refuses a case whose protocol has no subject.
protocol = "dhcpv4"                     # or "dns"

# The provenance rows these bytes are evidence for, by row id. At
# least one, and each must appear in docs/provenance.md.
provenance = ["dhcp-unasked-option-set"]

request = "request.hex"
response = "response.hex"                # absent where nothing replied

[capture]
observed = "2026-11-21"                 # the date it was seen
server = "dnsmasq 2.91, Debian 13, ..." # and its configuration
client = "ISC dhclient 4.4.3-P1, ..."
link_type = "EN10MB"                    # what the frames are frames of
pcap = "lbrlab-...-dhcp.pcap"           # kept outside this repository
pcap_sha256 = "81255c28..."
frames = "1 and 2 of 8"                 # which frames of it these are
write_up = "linux-bridge-lab.md, experiment 2"
request_bytes = 342                     # what each fixture decodes to
response_bytes = 342                    # absent where nothing replied

# The configuration the capture was taken against, as data.
[network]
name = "n1"
interface = "gw-n1"                     # named under the namespace `root`
server_address = "10.0.0.1"             # what the interface was observed to hold
prefix_length = 24
lease_seconds = 43200
accept_client_names = true              # absent means off, which is
                                        # teneral's default and not the
                                        # reference implementation's

resolvers = ["10.0.4.1"]                # the upstreams it forwards to,
                                        # which decide whether `ra` is set

[[network.ranges]]
name = "pool"
first = "10.0.0.100"
last = "10.0.0.150"

# The suffixes it is authoritative for, and the records inside them.
[[network.zones]]
suffix = "n1.lab"
ttl_seconds = 600

[[network.records]]
name = "printer.n1.lab"                 # the whole owner name
address = "10.0.0.31"                   # an address record is the only
                                        # type a zone publishes today

# Any lease the server already held when the exchange was captured, in
# the order the names were claimed.
[[network.leases]]
address = "10.0.0.128"
mac = "fa:16:3e:00:01:0a"
hostname = "kettle"                     # absent is a lease with no name

[comparison]
status = "compared"  # "pending" or "compared"; see below
expect = "answer"    # or "silence", where teneral sends nothing
fields = ["xid", "chaddr", "option-codes", "option-51"]
agree = ["yiaddr-matches-ip-destination"]
diverges = ["siaddr", "payload-length"]
asserts = """
What the comparison asserts: what must match, what deliberately need
not, and why.
"""
```

Unknown keys are an error, so a mistyped `provenence` fails instead
of leaving a case that cites nothing while looking as though it cites
something. `request_bytes` and `response_bytes` are the integrity
check on the fixtures: an accidental edit to a frame fails here rather
than quietly changing what the corpus claims was observed.

#### Why a case carries a configuration

A reply is not a function of the request alone. A DHCP reply's lease
time comes from the network, its mask and broadcast address from the
prefix the arrival interface holds, and which address is offered
depends on what the store has already given away. A DNS answer is
*entirely* a function of the configuration: which names the network
holds, at which addresses, how long a resolver may keep them, and
whether there is anywhere to forward what the network does not hold.
So a subject that took only a datagram could answer only against a
configuration nobody had written down, and the rig would be comparing
teneral's reply with an answer to a different question.

One `[network]` table serves both protocols, because it describes a
network and not a front-end: an operator writes a network's zones and
its ranges in the same place, and each subject reads the part it
answers from. `[[network.zones]]`, `[[network.records]]` and
`resolvers` are the DNS half, and the order of `[[network.leases]]` is
load-bearing for both -- between two leases claiming one name the
store gives it to the incumbent, so a list written the other way round
is a different experiment.

`[network]` is therefore the experiment's own configuration, as data
rather than as prose in `capture.server`. The harness builds a store
from it in memory, through the store's own public writes and as an
ordinary operator uid, and asks the subject to answer the captured
request against it. `[[network.leases]]` is part of that configuration
in the same sense as the ranges: a renewal, a release and a refusal
are all answers to a client the server has a record of, and each lease
listed was granted by an earlier exchange of the same capture.

`accept_client_names` is part of it for a sharper reason: the two
implementations default the other way round. The reference
implementation takes a client's name unless told not to, and teneral
does not take one unless told to, so a case captured against a server
that was taking them has to say so or the comparison would be against
a configuration the capture was not taken under -- and it would fail
on option 12 for a reason that is the case's rather than the code's.

#### What a case may assert on

`fields` names what must match the capture, `agree` names what must
hold within each reply on its own, and `diverges` names what must
*differ* because teneral differs on purpose. A case that names nothing
in any of the three fails like a case that names no provenance row:
both read as settled and establish nothing. The exception is a case
whose `expect` is `silence`, where there is no reply to have fields.

The names are the protocol's own, and so is the message a mistyped one
gets: each subject knows its own vocabulary, and naming a DHCP field in
a DNS case fails saying which names that case may use.

For a `dhcpv4` case:

| Name | What it compares |
|------|------------------|
| `op`, `htype`, `hlen`, `hops`, `xid`, `secs`, `flags`, `ciaddr`, `yiaddr`, `siaddr`, `giaddr`, `chaddr`, `sname`, `file` | that field of the BOOTP message |
| `option-codes` | the option codes the reply carries, in order |
| `option-<code>` | the value of one option, which both replies must carry |
| `ethernet-destination` | the hardware address the frame went to |
| `ip-source`, `ip-destination` | the addresses the packet went between |
| `payload-length` | the octets of BOOTP message |
| `yiaddr-matches-ip-destination` | that the address offered is the address the reply went to |
| `chaddr-matches-ethernet-destination` | that the hardware address named is the one the frame went to |

For a `dns` case:

| Name | What it compares |
|------|------------------|
| `id` | the query identifier the reply echoes |
| `flags` | the whole sixteen-bit flags word |
| `qr`, `aa`, `tc`, `rd`, `ra` | one flag bit, named, so that a case can compare the ones it means and declare one divergent |
| `opcode`, `rcode` | the four-bit opcode and response code |
| `question` | the question section: name, class and type |
| `question-count`, `answer-count`, `authority-count`, `additional-count` | one count out of the header |
| `answer-records`, `authority-records`, `additional-records` | that section's records in order -- owner name, class, type and data -- *without* their lifetimes |
| `answer-ttls`, `authority-ttls`, `additional-ttls` | that section's lifetimes, in record order |
| `message-length` | the octets of DNS message |
| `counts-match-sections` | that each count in the header equals the number of records actually present |
| `answer-names-the-question` | that every answer record is owned by the name that was asked about |

Two notes on the DNS set. The records and the TTLs are separate
because two implementations legitimately publish one record at two
lifetimes, and a comparison that could not say "the same record, a
different TTL" would have to call that a different record -- which is
exactly the case for a record teneral projects from a lease, published
with no cacheable lifetime where the reference gives its own
configuration's ([dns.md](dns.md#the-lifetimes)). And an owner name is
compared as a *name*: compression is
followed on the way in, so a name written out in full and the same name
written as a pointer read the same, with the encoding showing up in
`message-length` instead. The last is not pedantry -- see *A length
difference that is not a defect* below.

An EDNS OPT record is read with the rest of the additional section, and
RFC 6891 reuses two of its fields: what is a class in every other
record is the sender's UDP payload size, and the lifetime slot is the
extended response code and flags. `additional-ttls` on a reply whose
additional section is an OPT therefore asserts on those flags rather
than on a lifetime, which is the honest reading of the field and worth
asserting.

The two agreements are how a case holds a reply whose address teneral
chose differently: which address comes out of a pool is teneral's own
choice and dnsmasq's is by client identity, so a case asserts that the
two fields agree with each other rather than that either equals what
dnsmasq picked.

`ethernet-destination` cannot be asserted on a reply teneral sends by
ordinary routing, because the kernel resolves that address and teneral
never chooses one; the harness says so rather than comparing a zero.
Nothing compares the IPv4 identification, the differentiated-services
field or either checksum: for two of teneral's three delivery paths
the kernel writes them, so they are not teneral's bytes.

### The fixture format

Two-digit hex bytes, `#` comments to end of line, whitespace
anywhere. The harness strips the comments and decodes the rest, so the
annotations are a reading aid and cannot change a verdict; a token
that is not exactly two hex digits is an error rather than a guess.

```
# Ethernet: dst ff:ff:ff:ff:ff:ff, src fa:16:3e:00:01:0a, type 0x0800
ff ff ff ff ff ff fa 16 3e 00 01 0a 08 00

# Options, one per line, in the order they were sent.
35 01 02                                  # option 53 message-type: OFFER (2)
```

Hex text rather than a binary blob so that a change to a fixture is a
diff a human can read.

**What a fixture holds depends on the protocol.** A DHCPv4 fixture is a
whole frame, link layer included, because the measurements the rig has
to defend include where a reply was addressed and not only what it
said: a reply to a client with no address goes to an address nobody
holds yet, in a frame addressed to the hardware address the client does
hold. A DNS fixture is the DNS message carried inside the frames of the
same kind of capture and nothing below it, because a DNS exchange is
ordinary unicast UDP between two addresses that both exist -- there is
no addressing decision to assert, so carrying the Ethernet, IP and UDP
headers would be carrying bytes no case could compare.

`capture.link_type` still records the capture's own link layer in both
cases, because it is a fact about the pcap the fixture was taken from.
`request_bytes` and `response_bytes` count the octets of the fixture,
which for a DNS case is the DNS message.

#### A length difference that is not a defect

hickory writes an answer's owner name out in full where dnsmasq writes
a two-octet pointer back to the question's copy of it, so a
`printer.n1.lab` A reply is 73 octets here against the captured 59.
Message compression is optional in RFC 1035 section 4.1.4 and a
conforming receiver has to accept either form, so this is a divergence
to declare and not a bug to chase: a DNS case either puts
`message-length` in `diverges` with that as the reason, or compares it
only where both implementations encode the same way. `answer-records`
compares the names themselves, which is the assertion worth making.

## What the harness checks

`teneral/tests/differential/main.rs`, run by `make test`:

1. The corpus is not empty. An empty corpus is the one way this rig
   can pass while checking nothing.
2. Every directory loads: `case.toml` is present, parses, and has no
   unknown keys.
3. **Every case names at least one provenance row, and every row it
   names exists.** This is the check the rig was built for.
4. Every fixture decodes, to the number of bytes the case recorded.
5. Every case says what it asserts, in prose, and names at least one
   field assertion. An empty `asserts` leaves a captured exchange in
   the tree with nothing recorded about what it is meant to establish,
   and a case naming no field reports a comparison that checks
   nothing.
6. **Every case's `protocol` has a registered subject.** A case naming
   a protocol nothing in this repository answers fails, and the
   failure names the protocols that do have one. This is what keeps a
   third protocol from arriving as a copy of a second one's directory
   with its strings edited: its cases have to come in the commit that
   registers the subject which answers them.
7. A case's `status` is `compared`. The state `pending` is what a case
   was in before its front end existed, and check 6 has made it
   unreachable -- a case can only be in the corpus if something
   answers its protocol, and then there is no reason for its
   comparison not to run. It is still a spelling the harness
   recognises, so that a case which uses it is told this rather than
   failing as an unknown value.
8. The subject answers the captured request against the case's
   `[network]`, and every field the case names is checked, in `fields`,
   `agree` and `diverges` alike.

To see the check that matters fail, break a citation and run the
suite:

```
sed -i 's/dhcp-unasked-option-set/dhcp-unasked-option-sets/' \
    teneral/tests/differential/corpus/*/case.toml
make test
```

It names the case, the row it cited, the closest row that does exist,
and what to do about it.

To see check 6 fail, copy a case and change nothing but its protocol:

```
cp -r teneral/tests/differential/corpus/dns-no-upstream-refuses \
      teneral/tests/differential/corpus/tftp-copied-by-hand
sed -i 's/^protocol = "dns"/protocol = "tftp"/' \
    teneral/tests/differential/corpus/tftp-copied-by-hand/case.toml
make test
```

## How a protocol becomes a subject

A front end that can answer a captured request registers a subject in
`teneral/tests/differential/subject.rs`: the protocol's name, and a
function from the case's configuration and the captured request to what
teneral did. Its cases arrive in the same commit, each naming that
protocol and reading `status = "compared"`.

What the protocol itself has to provide is a reading of its own replies
-- `subject::Reply`, which answers "how does this named field differ
between the capture and ours", "does this named agreement hold" and
"render this reply for a reader". Everything else is generic and was
written once: `corpus.rs` loads a case, `provenance.rs` checks its
citations, `fixture.rs` decodes hex, `configure.rs` builds the store
the case describes, and `compare.rs` runs the three lists. Adding DNS
beside DHCPv4 moved the BOOTP field names out of `compare.rs` and
changed nothing else in it, which is how that split stopped being a
claim.

**The comparison is field-wise and reports every difference.** An
earlier version of this document promised the opposite -- that the
harness "fails on a difference, naming the first byte that differs" --
and that was wrong rather than aspirational. Three things in a reply
cannot be compared byte for byte without asserting something false:
which address comes out of a pool, which is teneral's own choice; the
two checksums, which whoever puts the frame on the wire recomputes;
the IPv4 identification and differentiated-services fields, which on
two of teneral's three delivery paths the kernel writes; and whether a
name in a DNS answer is written out or compressed, which RFC 1035
section 4.1.4 leaves to the sender. So a case
names the fields it asserts, and a failing case lists all of them --
one byte offset tells a reader that two frames differ, where a list of
fields tells them what teneral got wrong, which is usually more than
one thing and never usefully described by whichever comes first in the
frame.

**What a DHCPv4 subject did includes where it sent it.** It returns the
reply's bytes together with the delivery the send path chose --
broadcast, unicast by ordinary routing, or a frame below the IP layer
-- because half of what this corpus has to defend is the addressing: a
reply to a client with no address goes to an address nobody holds yet,
in a frame addressed to the hardware address the client does hold. The
delivery is a value rather than a socket operation precisely so that
it can be compared here, where no socket below the IP layer may be
opened and there is one interface to send on.

The DNS subject has no such value and needs none, which is the same
reason its fixtures are messages rather than frames: a query comes from
a client that already holds an address, so the reply goes back by
ordinary routing and there is no addressing decision teneral makes. It
does bind a socket -- an ephemeral loopback port, serving the catalog
the case's configuration builds -- because the bytes being compared are
what hickory's own encoder emitted, and the only way to have those is
to ask for them.

**A silence is an answer and is compared as one.** `expect =
"silence"` says teneral sends nothing, and the case fails if it sends
something. Two kinds of case use it: one where the capture holds no
reply either, and one where the reference implementation answered and
teneral deliberately does not. The second is the more valuable, and
the harness says which it is in the failure message.

A deliberate divergence from dnsmasq is asserted rather than deleted.
A case that is removed because teneral does something else on purpose
is indistinguishable, a year later, from a case nobody wrote -- so the
field goes in `diverges`, where it fails if it ever starts matching
and somebody then decides whether the case or the code moved.
