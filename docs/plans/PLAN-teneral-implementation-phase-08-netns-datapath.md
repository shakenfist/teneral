# Phase 8: the namespace datapath

## Planning effort

**High.** This phase decides which network a request belongs to,
which the master plan's own definition puts in the high band, and
it does so by moving the sockets that decide it into separate
kernel namespaces. It also touches the bytes of a DHCPv4 answer --
not their encoding, but where the address those bytes are derived
from is read, which is the same defect wearing a different coat.
A mistake here is silent, cross-network, or both: the failure mode
is not a crash but a client on one network being handed another
network's gateway.

The master plan specifies no separate review effort for this
phase. The step table names one per step.

## Scope

The master plan sketches this phase in four lines
(`PLAN-teneral-implementation.md:678-681`):

> **Phase 8: Namespace datapath.** `setns` and one process over
> many networks, per 1c. The consolidation payoff, and the phase
> that tests whether phase 3's storage trait survives contact
> with a second backend.

That sketch was written before phases 1 to 7a executed and the
survey found two of its premises wrong. What follows is the scope
as surveyed.

**In scope.**

- Entering a network namespace to create sockets, per 1c's
  measured constraint, and naming the namespace on the command
  line.
- Fixing every read that silently follows the *calling thread's*
  namespace rather than the socket's. This is the phase's real
  content and the sketch does not mention it.
- Serving several namespaces, and a namespace holding several
  interfaces, from one process -- the consolidation payoff.
- Bounding the blast radius of a failure to the network it
  happened on, and making the daemon's exit status tell a service
  manager the truth.
- Measuring the per-namespace footprint and throughput, and
  recording a decision gate on whether a second storage backend is
  ever needed.
- Extending the lab rig in `homelab-deployments-lfs` as far as
  these measurements need, and recording its merge there.

**Out of scope, each for a reason.**

- **A second storage backend.** The sketch reads as an obligation
  to build one and the survey found no support for that; see
  decision 10. This phase measures whether one is needed and
  records the answer.
- **Dynamic networks.** Interfaces are resolved once at startup
  and that does not change here. Shaken Fist creates and destroys
  networks at runtime, so serving a namespace that appears after
  the daemon started is real work -- it is phase 9's, because
  phase 9 is where a consumer that needs it appears, and designing
  it now would be designing against a guess. Decision 6 states
  what this phase does instead.
- **A systemd unit.** `AmbientCapabilities` has nowhere to land:
  there is no unit file in this repository and packaging is 7b's.
  This phase states the capability set and `docs/` records it.
- **IPv6**, per open question 6, as in every phase so far.
- **Fixing phase 7a's four unanswered `consider` findings** beyond
  the two that are this phase's business. See *What the survey
  found*, item 7.

## What the survey found

Two sub-agents ran read-only over the tree, and the management
session verified every claim this section turns into a decision.
The false claims have been corrected at their source in the same
commit as this plan, as the skill requires, so a later step does
not redo it.

**1. The tree states, in three places, that namespace support is a
change to two functions. It is false, and it is the most
load-bearing stale claim in the repository.**

`teneral/src/dns.rs:27-30` says that creating a socket inside a
namespace and giving it to a runtime outside "is then a change to
[`bind_udp`] and [`bind_tcp`] and to nothing else". `docs/dns.md:1030`
and `PLAN-teneral-implementation-phase-06-dns.md:1630` repeat it.

Two things follow the calling *thread's* namespace, not the
socket's:

- **The address a DHCPv4 answer is derived from.**
  `Interfaces::facts` (`teneral-dhcp/src/datapath/interface.rs:173`)
  ignores the socket the `Interfaces` value holds and calls the free
  function `addresses`, which calls `getifaddrs` (`:252-257`). That
  module's *own* doc comment (`:21-24`) says `getifaddrs` answers
  "in the calling thread's namespace". It is called for every
  datagram, at `teneral/src/dhcp.rs:517`, on a runtime worker, and
  at startup at `dhcp.rs:206` and `dns.rs:377`. Under namespaces
  the answer is either a refusal naming an interface that is
  plainly there, or -- worse, and this is the one that ships -- the
  address of an identically named interface in the daemon's own
  namespace. A client would be handed another network's gateway and
  nothing would log an error.
- **The DNS upstream sockets**, probably. The forwarder is built
  with `ForwardZoneHandler::builder_tokio`
  (`teneral-dns/src/upstream.rs:201`), and hickory's
  `TokioRuntimeProvider` appears to create its UDP and TCP sockets
  at query time on runtime threads. If so, every network forwards
  out of the daemon's namespace, and two networks whose upstreams
  are the same address reach the same resolver. **This is not
  verified.** It rests on reading the vendored crate rather than on
  running anything, and phase 6 established the hard way that a
  decision taken before the measurement is one the measurement may
  contradict -- three of its own decisions were overturned that
  way. Step 8a measures it before step 8e touches it.

The ioctl-based reads -- `index_of`, `name_of`,
`hardware_address` (`interface.rs:100,121,145`) -- are namespace-
correct for free, because they go through a socket rather than
through a fresh netlink call. They are only correct if
`Interfaces::open()` itself ran inside the namespace, which today
it does not (`datapath/mod.rs:133,144`).

**2. "A namespace holding more than one interface was never
tested" is largely stale.** `PLAN-teneral-implementation.md:1293-1316`
and `ARCHITECTURE.md:134-136` say so. The lab's `root` configuration
*is* one namespace holding two interfaces, and teneral has been run
in it: experiment 6 served DHCPv4 on both `gw-n1` and `gw-n2`, each
holding `10.0.0.1/24`, and experiment 10 did DHCP and DNS on both.
`IP_PKTINFO` for arrival and egress and per-interface
`SO_BINDTODEVICE` are already in the code
(`teneral-dhcp/src/datapath/socket.rs:127,161,543`;
`datapath/mod.rs:137`). What remains untested is narrower and is
this phase's: the same thing inside a **non-root** namespace, and a
mix where one namespace holds several interfaces and another holds
one.

**3. Phase 8 does not owe a second storage backend.** Open question
5 (`:353-359`) asks it to "measure whether Shaken Fist's scale needs
something else rather than guessing now". `docs/api-design.md:1077-1083`
and `docs/binding-store.md:27` call a second backend "foreseeable".
Only `PLAN-teneral-implementation-phase-03-binding-store.md:340`
("phase 8 exists to put a second backend") and the sketch read as an
obligation, and no plan anywhere names a candidate backend. See
decision 10.

**4. The trait is as phase 3 promised.** `#[async_trait] pub trait
BindingStore: Send + Sync` with `read() -> Box<dyn ReadHandle>`
(`teneral-store/src/store.rs:144,242`) -- dyn-compatible,
confirmed. "A network parameter on every method" is false as an
absolute and deliberately so; the exceptions are enumerated in the
trait's doc comment, as 3b's brief required. One implementation
exists, `SqliteStore` (`sqlite.rs:581`). The daemon's `dhcp::start`
and `dns::start` take a concrete `Arc<SqliteStore>`
(`dhcp.rs:121`, `dns.rs:264`), so a second backend would touch
those two signatures and little else.

**5. The DNS front-end's store views are driven by clients, not by
operators.** `PLAN-teneral-implementation.md:1515-1534` records
that the datapath bounds itself to one view per socket, so the
views it can hold at once is "the number of interfaces an operator
configured rather than a number a client can drive". That holds for
DHCPv4. It does **not** hold for DNS: every query calls
`store.read()` (`teneral-dns/src/handler.rs:229`,
`reverse.rs:159`), each view spawns a thread
(`teneral-store/src/sqlite.rs:1583`), and hickory spawns a task per
UDP request. No permit covers it. Multiplying that by namespaces is
exactly what this phase does, so step 8g measures it.

**6. The seam phase 6 built is real, and the DHCP one is less
ready.** `dns.rs`'s `bind_udp` and `bind_tcp` (`:493,510`) create a
`socket2::Socket`, name the device, bind, and only then call
`from_std` -- which is the order a namespace needs, and the
documented reason `socket2` is a dependency. But `from_std` needs a
runtime context, and so does `AsyncFd::register_with_interest` in
`Receiver::new` (`teneral-dhcp/src/datapath/receive.rs:160`, whose
doc comment says "Must be called with a runtime running"). Both
create-and-register in one call. Decision 3 splits them.

**7. Phase 7a's close-out is incomplete, and two of its findings are
this phase's.** PR #22 received a fourth automated review at
2026-12-01T01:38:07Z -- after its last commit (`793cc716`,
01:27:33Z) and before its merge (09:50:01Z) -- and nothing answered
it. The phase file's "third review round" answers the *third*
review. Its two `doc` and four `consider` findings are in no
*Future work* entry, no page in `docs/` and no issue. The operator
ruled on 2026-12-25 that this phase's planning commit records them
all, files the real ones as issues, and folds into this phase only
those that are genuinely datapath business. Recorded here so the
next reader does not conclude the review was answered and lost.

**8. The lab's most recent evidence is unpushed.** Experiments 9
and 10 (`cd056c7`, `4596ff0`) exist only on the local branch
`linux-bridge-lab-home-lan` in `homelab-deployments-lfs`, two ahead
of `origin/main`. Step 8a pushes them before adding to them, since
a phase resting on evidence that exists on one disk is a phase that
cannot be reviewed.

**9. A daemon whose socket died reports success.** Verified: the
`stop` future's select arms log and resolve
(`teneral/src/serve.rs:189-205`), `serve` returns `Ok`, and
`main.rs:33` maps that to `ExitCode::SUCCESS`. The log line calls
the condition "worse than one that stopped"; the exit code says
everything is fine, so `Restart=on-failure` would not restart it.
Decisions 7 and 8.

**Not stale, and worth one sentence:** everything the sketch says
about 1c is accurate, the `root` convention is exactly as phase 5
left it, and the already-bound-socket hand-off phase 6 built is the
seam this phase needs. Three of the four claims checked in the
sketch's neighbourhood held.

## Decisions

### 1. A namespace is named on the command line, joined to the interface by a slash

`--dhcp-interface ns-gw1/eth0`, `--dns-interface ns-gw1/eth0`. A
bare `eth0` keeps meaning `root/eth0`, so every existing
invocation, test and document stays correct and the flag gains a
form rather than changing one.

The separator is available and unambiguous because the store
already refuses it in both halves: `validate_name_part`
(`teneral-store/src/ops.rs:169-181`) rejects `/` in a namespace and
in an interface name, so that `a/b` plus `c` and `a` plus `b/c`
cannot become one event. The CLI can therefore split on the first
slash and be certain of both halves.

The namespace cannot come from the store instead. Attachments are
keyed by `(namespace, ifname)` and there is no lookup by interface
name alone, so `--dhcp-interface eth0` could not be resolved
without a scan that might find two answers. It should not come from
the store in any case: `teneral/src/dhcp.rs`'s module documentation
states that writing configuration is not a privileged action, and
which namespace a privileged process enters is precisely a
privileged decision. An operator who can write to the store must
not thereby choose which namespaces the daemon joins.

### 2. Sockets are created on one dedicated thread per namespace, and never on a runtime worker

Straight from 1c's measured constraint
(`PLAN-teneral-implementation-phase-01-research-spikes.md:468`):
`setns(CLONE_NEWNET)` moves the calling *thread*, and a socket goes
on serving the namespace it was created in for as long as it is
open, including after its creating thread has exited. 1c
demonstrated this rather than reasoning it -- a worker entered
`ns-gw1`, bound a DHCP socket, handed the descriptor over and
exited without moving back, and the main thread, which never left
the root namespace, then served a real client on the dead thread's
socket.

So: one thread per namespace, which enters it, creates every socket
that namespace needs, and hands the descriptors out. Nothing in the
runtime needs to know a namespace exists. `setns` is never called
on a tokio worker, because a worker that moved and did not move
back would silently poison every later task scheduled onto it --
the one failure in this phase that no test would catch, since it
depends on which worker a task lands on.

### 3. Creating a socket and registering it with the runtime become two steps

Both front-ends currently do them in one call, and both calls need
a runtime: `bind_udp` and `bind_tcp` end in `from_std`
(`teneral/src/dns.rs:500,517`), and `Receiver::new` ends in
`AsyncFd::register_with_interest`
(`teneral-dhcp/src/datapath/receive.rs:160`). The namespace thread
is deliberately outside the runtime, so neither can run there as
written.

The split: the namespace thread returns owned descriptors, and
registration happens on the runtime afterwards.

The alternative was to call `Handle::enter()` on the namespace
thread so that `from_std` works there. Rejected: it puts a runtime
guard on a thread whose whole purpose is to be outside the runtime,
and it makes the registration the property of a thread that is
about to exit. The split is more code and it is honest about which
side of the boundary each half lives on.

### 4. An address is read on a thread inside the namespace, not through the socket `Interfaces` already holds

This is the decision a reviewer is most likely to argue with, so
the argument against it goes first.

The cheap fix for finding 1 is to stop calling `getifaddrs` and ask
the socket instead -- `SIOCGIFADDR` and `SIOCGIFNETMASK` through
the same `ask()` helper that `index_of`, `name_of` and
`hardware_address` already use (`interface.rs:100,121,145`). The
socket was created in the namespace, so the answer is
namespace-correct for free, with no thread, no channel and no
lifetime to manage. It is the obvious change and it is wrong.

`only_address` (`interface.rs:344-358`) **refuses** an interface
that holds more than one IPv4 address, with `Error::SeveralAddresses`
naming the count. That refusal is deliberate: an answer derived from
one of several addresses, chosen by whichever the kernel listed
first, is the silent cross-network wrong answer this project exists
to prevent. `SIOCGIFADDR` returns the primary address and cannot
report that there were others. Switching to it would turn a refusal
into a confident wrong answer, in the exact place phase 5 wrote
"silently wrong in phase 8" as a warning
(`PLAN-teneral-implementation-phase-05-dhcpv4.md:533`).

So the namespace thread does not exit after creating sockets. It
stays as that namespace's address oracle and answers `facts()` over
a channel, and `getifaddrs` keeps its enumerate-and-refuse
semantics. The costs are stated plainly: a channel round trip per
DHCPv4 request, and one live thread per served namespace for the
daemon's life. Both are bounded by configuration rather than by
clients -- the existing rule that a socket answers one packet at a
time still holds -- and step 8g measures the round trip rather than
assuming it is free.

The alternative worth revisiting, if 8g finds the round trip
material, is a netlink socket opened inside the namespace and kept,
with the address parse done by hand. That trades a thread for
either a dependency or unsafe parsing of a kernel protocol, which is
a bad trade to make on a guess and a reasonable one to make on a
measurement. Recorded in *Future work* rather than taken now.

### 5. `root` stays the word for "do not enter a namespace", and `.` and `..` are refused

Inherited, not chosen. `UNNAMESPACED = "root"`
(`teneral-dhcp/src/datapath/mod.rs:102`) and its doc comment
already says it is "the one a datapath that does move between
namespaces will have to agree with". Phase 5 picked a word rather
than a character for reasons that still hold, and reopening it
would invalidate every attachment in every store.

What that costs is unchanged and is a refusal rather than a wrong
answer: a real namespace called `root` collides with the
unnamespaced interfaces, and the store refuses the second claim
naming the holder.

One new guard. `validate_name` admits `.` and `..`, which
`validate_name_part` does not catch because neither contains a
slash. A namespace is turned into the path `/var/run/netns/<name>`,
where both are directory traversal with a plausible story. They are
refused where the path is built, not in the store, because the store
is right that they are legal names -- it is this phase that gives
them a second meaning.

### 6. A namespace missing at startup refuses to start; one deleted at runtime is documented, not detected

Refusing at startup matches what the daemon already does for an
interface no network has claimed (`cli.rs:105-112`), and it names
the namespace in the refusal.

Deletion at runtime cannot be detected cheaply and this phase does
not pretend otherwise. An open file descriptor keeps a namespace
alive (`docs/provenance.md:149`), so the sockets go on working and
no error ever fires -- the daemon serves a namespace that `ip netns
list` no longer shows, and a freshly created namespace of the same
name is not served. That is a surprising enough behaviour to be
written into `docs/` as its own paragraph. Detecting it belongs with
dynamic networks in phase 9, where something actually creates and
destroys namespaces.

### 7. A dead socket stops its own network, not the daemon

Today one dead socket stops everything (`teneral/src/serve.rs:189-205`).
The reasoning recorded there is sound and this decision keeps it:
"a daemon that holds the protocol's port while answering nothing on
it is worse than one that stopped". The flaw is the scope, which
was invisible while one process served one machine's interfaces and
becomes the whole problem when it serves hundreds of networks --
one network's failure taking out the other ninety-nine is a worse
outcome than the one the rule was written to prevent.

So the rule is applied per network instead of per process. A failed
socket closes that network's sockets, so nothing holds the
protocol's port on that interface while answering nothing, and the
daemon logs it naming the interface, the namespace and the network,
and goes on serving the rest. When the last served network has gone,
the daemon stops, because then the process-wide statement is true
again.

The operator ruled on 2026-12-25 that this phase takes this on
rather than deferring it.

### 8. The daemon exits non-zero when it stops because something failed

A two-line fix next to decision 7 and verified as a real defect
(finding 9): `serve` returns `Ok` after a socket died, so
`ExitCode::SUCCESS` tells a service manager that a daemon which
gave up on its sockets is fine, and `Restart=on-failure` does
nothing. `serve` returns an error in that case and `main`'s existing
match turns it into `ExitCode::FAILURE`. SIGINT and SIGTERM stay
successful, because a daemon asked to stop and stopping is not a
failure.

This is strictly a correctness fix that the plan would normally only
record. It is taken here because decision 7 rewrites the same
`select!` in the same commit, and leaving a verified wrong exit code
in code this phase is already editing would be perverse.

### 9. The upstream forwarder is measured before it is touched

Finding 1's second half is unverified, and phase 6 is the reason
that matters: its lab measurements contradicted three of its own
decisions, and the phase file says in terms that the measurement
comes first. If the forwarder does create its sockets on runtime
threads, the fix is a namespace-aware `RuntimeProvider` handed to
`builder_with_config` rather than `builder_tokio`, and the fix is
step 8e. If it does not, 8e is not written and the finding is
recorded as a false alarm with the measurement that cleared it.

Either way the measurement is cheap -- two namespaces, two stub
resolvers on the same address answering differently, and a query to
each -- and the wrong answer is a cross-network leak, which is the
class this project exists to prevent.

### 10. This phase measures whether a second storage backend is needed, and does not build one

The sketch says this phase "tests whether phase 3's storage trait
survives contact with a second backend", and
`PLAN-teneral-implementation-phase-03-binding-store.md:340` goes
further: "phase 8 exists to put a second backend". Open question 5,
which is the governing statement, says something weaker and more
sensible -- the trait exists "so that phase 8 can measure whether
Shaken Fist's scale needs something else rather than guessing now".
No plan in the repository names a candidate backend.

Building a second backend to prove a trait is well shaped, with no
consumer asking for one, is work that produces a second thing to
maintain and no information a measurement would not give more
cheaply. So this phase measures footprint and throughput per
namespace and writes down the figure at which SQLite stops being
the answer, as a gate a later phase can test against. The sketch and
phase 3's line are corrected in this commit to say that.

What would change this: a measurement at Shaken Fist's scale showing
SQLite failing, or a consumer needing shared or remote state. Both
are phase 9's to discover, and phase 9 is where the trait gets its
second implementation if it ever gets one.

### 11. `named_once` is keyed by namespace and interface together

`teneral/src/serve.rs:81` refuses a list naming an interface twice,
over bare interface names. Two namespaces each holding an `eth0` is
the ordinary case here, not a conflict, so the check keys on the
pair. The failure it exists to catch -- two sockets on one port and
one interface, which the kernel reports as a port already in use,
naming neither the flag nor the interface -- is unchanged for a
genuine repeat.

### 12. `setns` is tested in the lab, and the unit tests prove everything around it

The build container runs `--network none` and unprivileged
(`Makefile:82`), which severs the network namespace outright, so
`setns` cannot be exercised there at all. That is not a gap to
apologise for; it is the same arrangement phases 5 and 6 worked
under, and both found their real defects in the lab.

The split in decision 3 is what makes this tolerable: the namespace
thread's *protocol* -- create descriptors, hand them over, answer
address questions, report failure -- is testable with a thread that
enters no namespace, which is what the unit tests do. The one
unit-untestable line is the `setns` call itself, and the lab is
where it is proved.

## Step plan

Steps run in the order below. 8a is first for the reason phase 6
established and phase 7a repeated: a decision taken before the
measurement is a decision the measurement may contradict. 8b before
8c and 8d, because the namespace thread has to exist before
anything can read an address on it or name one on the command line.
8e exists only if 8a says it does. 8f is independent of the
namespace work and could run anywhere, but it rewrites the same
`select!` that 8b's failure reporting touches, so it follows it.
8h needs everything. None of these may run in parallel in one
worktree.

| Step | Effort | Model | Isolation | Brief for sub-agent |
|------|--------|-------|-----------|---------------------|
| 8a | high | opus | none | **The lab, and the measurement the decisions rest on.** First, in `~/src/private/homelab-deployments-lfs`: the local branch `linux-bridge-lab-home-lan` is two commits ahead of `origin/main` with experiments 9 and 10 on it. Push it, because the rest of this phase cites those experiments. Then extend `roles/linux_bridge_lab` for the mixed case. The templates are already parameterised -- `lbr-lab-gateway.j2` loops over `linux_bridge_lab_gateways` (name, bridge, netns, mac, cidr) and `lbr-lab-endpoint.j2` takes everything as arguments -- so the shape lives in `defaults/main.yml`. Add a third bridge, a third gateway and two more endpoints, and arrange three gateways over two namespaces: `ns-gw1` holding **two** gateway interfaces both on `10.0.0.1/24`, and `ns-gw2` holding one. Note the one template limitation found by reading: `inner_location` only checks the root namespace and the configured name, so changing an entry's `netns` while its interface sits in the old namespace reports "absent" -- document it rather than fixing it, or make it check every namespace. Namespaces have no uplink and no default route, so **a forwarding test needs stub resolvers running inside each namespace**; that is new rig and it is the point of the next sentence. Then take two measurements and write both into `docs/linux-bridge-lab.md` as experiment 11, with the commands and their actual output, following the shape of experiments 9 and 10. (i) **The upstream-forwarder question, which decision 9 turns on**: run teneral serving two namespaces, each network configured with an upstream resolver *at the same address* but answering differently -- a stub in `ns-gw1` answering `probe.test A 192.0.2.1` and a stub in `ns-gw2` answering `192.0.2.2` -- and record which answer each network's client gets. Getting its own network's answer clears the finding; getting the other's, or a timeout, confirms a cross-network leak. (ii) **The `facts()` question**: with an interface named `eth0` in the root namespace holding an unrelated address, and an `eth0` inside `ns-gw1` holding `10.0.0.1/24`, serve the namespaced one and record which address appears in a DHCPv4 OFFER's option 3 and option 54. This is the defect finding 1 predicts, and recording it as observed behaviour before it is fixed is what makes the fix provable. Both are observations of a running program: cite no source line for them. Commit subject: "Measure a datapath that has moved namespace." |
| 8b | xhigh | opus | none | **The namespace thread, and the create/register split.** Read decisions 2, 3, 4, 5 and 12, and 1c's constraint at `docs/plans/PLAN-teneral-implementation-phase-01-research-spikes.md:468-500` in full -- it is measured and it is the specification for this step. Add a namespace module to `teneral-dhcp`'s datapath (it holds `UNNAMESPACED` at `datapath/mod.rs:102` and the socket code, so it is where this belongs; `teneral-dns` depends on nothing of the sort and will call into it). It gives: a handle that owns one thread per namespace; the thread enters `/var/run/netns/<name>` with `setns(CLONE_NEWNET)` and stays there; `root` means do not enter and do not spawn; `.`, `..` and any name that is not a single path component are refused where the path is built, with the namespace in the message. The thread's protocol is a channel: create-sockets requests return owned descriptors, address requests return `ServerFacts`, and it reports its own failure. Split `datapath::open` (`datapath/mod.rs:132`) so the socket creation -- `Interfaces::open`, `index_of`, `UdpSocket::open`, `serve_only`, `bind`, `PacketSocket::open` -- happens on that thread and `Receiver::new`'s `AsyncFd::register_with_interest` (`datapath/receive.rs:160`) happens on the runtime afterwards; its doc comment already says it needs a runtime running. Do the same for `teneral/src/dns.rs`'s `bind_udp` and `bind_tcp` (`:493,510`): keep the `socket2` create-name-bind order, which exists for exactly this, and move `from_std` to the runtime side. Do **not** call `Handle::enter()` on the namespace thread -- decision 3 says why. Unit tests cover the whole protocol with a thread that enters no namespace: the handle's lifecycle, that `root` spawns nothing, every refused name, a create request, an address request, and a failure report. The `setns` call itself is proved in 8h and not here, because `make test` runs `--network none` (`Makefile:82`). Network scope: the handle is **per namespace**, and a namespace holds several networks, so nothing in it may cache anything network-shaped. Commit subject: "Create a socket inside a network namespace." |
| 8c | high | opus | none | **Read an address in the right namespace.** Read decision 4 in full, including the argument it rejects, because the rejected fix is the one that will look right while reading the code. The defect: `Interfaces::facts` (`teneral-dhcp/src/datapath/interface.rs:173`) calls the free function `addresses` (`:252`), which calls `getifaddrs`, which answers in the *calling thread's* namespace -- as that module's own doc comment says at `:21-24`. It is called per datagram at `teneral/src/dhcp.rs:517` on a runtime worker, and at startup at `dhcp.rs:206` and `dns.rs:377`. Route all three through 8b's namespace thread. **Do not** switch to `SIOCGIFADDR` through the socket `Interfaces` holds, however much cheaper it looks: `only_address` (`interface.rs:344-358`) refuses an interface holding several addresses with `Error::SeveralAddresses`, and `SIOCGIFADDR` cannot report that there were others, so the refusal would become a confident wrong answer -- which is the thing phase 5 wrote "silently wrong in phase 8" to warn about (`PLAN-teneral-implementation-phase-05-dhcpv4.md:533`). The enumerate-and-refuse semantics are the behaviour under test and must not change: keep the existing unit tests for `NoAddress` and `SeveralAddresses` passing untouched. Also confirm `Interfaces::open()` is called on the namespace thread for every served interface, so that `index_of`, `name_of` and `hardware_address` (`:100,121,145`) are namespace-correct through their socket. Then fix the three stale claims that say this change is unnecessary: `teneral/src/dns.rs:27-30`, `docs/dns.md:1030` and the phase 6 plan's `:1630` -- the first two are code and docs this step owns; for the phase file add a correction line rather than rewriting the record. Commit subject: "Read an address in the receiving namespace." (The subject first written here was 53 characters, and the hook that enforces 50 refused it.) |
| 8d | high | opus | none | **The command line, and the daemon's startup.** Read decisions 1, 5, 6 and 11. Teach `--dhcp-interface` and `--dns-interface` (`teneral/src/cli.rs:112,132`) the `<namespace>/<ifname>` form, splitting on the first slash, with a bare name still meaning the namespace `root`. The store refuses `/` in either half (`teneral-store/src/ops.rs:169-181`), so both halves are unambiguous once split -- say that in the parser's comment, because it is the reason the syntax is safe. Update both flags' doc comments, which currently state "under the namespace `root`" as though it were the only possibility (`cli.rs:105-107,124-126`). Key `named_once` (`teneral/src/serve.rs:81`) on the pair, not the bare name: two namespaces each holding an `eth0` is the ordinary case and must be accepted, while a genuine repeat of the same pair is still refused naming the flag. Refuse at startup, naming the namespace, when it does not exist -- mirroring the existing refusal for an interface no network has claimed. The startup line per served interface already names the network, the namespace, the address and prefix; check it does so for a real namespace and not just for `root`. Put the namespace into the DNS failure `Label` and into every log line that currently gives a bare interface name, because two namespaces each with an `eth0` makes an unqualified name useless in a log. `teneral serve` with no namespaced interface must behave exactly as before, proved by phase 5's, 6's and 7a's daemon tests passing unchanged. Commit subject: "Name the namespace an interface is served in." |
| 8e | high | opus | none | **Conditional on 8a(i). Do not write this step if the measurement cleared the forwarder.** The DNS upstream path. 8a measured whether a forwarder built by `ForwardZoneHandler::builder_tokio` (`teneral-dns/src/upstream.rs:201`) creates its sockets on runtime threads and so forwards out of the daemon's namespace instead of the network's. If it does, give `forwarder()` a namespace-aware `RuntimeProvider` through `builder_with_config` instead -- the provider creates its UDP and TCP sockets through 8b's namespace handle. `forwarder()` is deliberately the one place a forwarder is built, per its own doc comment at `:180-185`, so the whole-network and per-name forwarders are fixed together and cannot drift; keep that property. Network scope: a forwarder is per network and several networks share a namespace, so the provider is keyed by namespace and the resolver configuration stays per network. The test that proves it is the lab's, because this is about which kernel namespace a socket lives in; the unit test that belongs here is that `forwarder()` is still the only constructor. Commit subject: "Forward from the namespace a query arrived in." |
| 8f | high | opus | none | **Failure isolation and the exit status.** Read decisions 7 and 8 and `teneral/src/serve.rs:185-205`, whose comments carry the reasoning this step keeps rather than discards. Today a dead socket resolves the `stop` future, `serve` returns `Ok`, and `main.rs:33` returns `ExitCode::SUCCESS` -- so `Restart=on-failure` does not restart a daemon that gave up. Two changes. First, apply the existing rule per network rather than per process: a failed socket closes that network's sockets, so nothing holds the protocol's port on that interface while answering nothing; log it naming the interface, the namespace and the network; and go on serving the rest. The daemon stops only when no served network remains, which is when the original process-wide statement becomes true again -- keep that sentence's reasoning in the code, since it is correct and only its scope was wrong. Second, `serve` returns an error when it stops for that reason, so the existing match in `main` yields `ExitCode::FAILURE`; SIGINT and SIGTERM stay successful. Tests: a daemon serving two networks loses one socket and still answers on the other, and its exit status is non-zero once both are gone. `wait_for_failure` is shared by both front-ends (it moved there in 7a), so check both paths. Commit subject: "Lose a network without losing the daemon." |
| 8g | high | opus | none | **The measurements, and the backend decision gate.** Read decision 10 and finding 5. Three figures, each measured in the lab rather than predicted, written into `docs/linux-bridge-lab.md` as experiment 12 and summarised in `docs/` here. (i) **Per-namespace footprint**: resident memory for one namespace, two, and three, with the per-namespace delta stated -- phase 6 deferred this explicitly at its `:398`, noting 83 private reverse handlers plus a forwarder and a resolver cache per catalog, so the per-network cost is expected to dominate the per-namespace one; say which does. (ii) **The channel round trip decision 4 accepts**: DHCPv4 requests per second through the namespace thread against the same binary serving from the root namespace, and DNS queries per second against phase 6's 5025 for a static record and 2113 for the miss that walks the precedence. If the round trip is material, that is the evidence for the netlink alternative decision 4 left in *Future work*, and it is recorded as such. (iii) **The store under namespaces**: finding 5 says DNS view and thread count is driven by clients, not operators -- every query calls `store.read()` (`teneral-dns/src/handler.rs:229`, `reverse.rs:159`), each view spawns a thread (`teneral-store/src/sqlite.rs:1583`), and no permit covers it. Measure threads and views at rest and under query load across three namespaces, and compare against `live_views()` and the bound the diagnostics report. Then write the gate: the figure at which SQLite stops being the answer, as a sentence phase 9 can test Shaken Fist's scale against. Do not build a second backend; decision 10 says why, and the gate is the deliverable. Commit subject: "Measure what a namespace costs." |
| 8h | high | opus | none | **The lab, serving namespaces for real.** The exit condition, and the step that has found the real defect in each of the last three phases. In the lab's extended rig from 8a, with the gateways in their namespaces (`lbr-lab-gateway netns`), run one teneral process serving the mixed configuration: `ns-gw1` holding two interfaces both on `10.0.0.1/24` and `ns-gw2` holding one, three networks over two namespaces, DHCPv4 and DNS on all three. Driven by the debugging client and nothing else, as phases 6 and 7a were. Record, with commands and actual output, in `docs/linux-bridge-lab.md`: a client in each network getting its own network's lease, options 3, 6 and 54 carrying that network's values and not another's -- which is the 8a(i) defect, now fixed, and the before-and-after is the proof; a forward and a reverse DNS answer per network; isolation, meaning a client in one network cannot obtain another's answer; a forwarded name reaching that network's own stub resolver and not another's; the capability set the process actually ran with, expected to be `CAP_SYS_ADMIN` for `setns` plus `CAP_NET_BIND_SERVICE` and `CAP_NET_RAW`, measured at uid 1000 as 1c measured its six-row matrix; and the daemon losing one network's socket and continuing to serve the others, which is 8f's behaviour in the field. A negative result here is a finding, not a failure, and is reported as loudly as a positive one. Commit subject: "Serve three networks in two namespaces." |
| 8i | high | opus | none | **Documentation, fold-back and phase 7a's unanswered review.** Three jobs. (1) Describe the namespace datapath in `docs/` without a plan in hand, as every phase has: how a namespace is named on the command line, the thread that owns it, which reads are namespace-sensitive and why, the capability set, what happens when a namespace is missing at startup, and -- as its own paragraph, because it is surprising -- that a namespace deleted at runtime is not detected, since a held descriptor keeps it alive (`docs/provenance.md:149`). Update `docs/dhcpv4.md` and `docs/dns.md` where this phase changed their claims, add the provenance rows for anything newly measured, and update `ARCHITECTURE.md` -- the shape of the system genuinely changed, and `:7` and `:134-136` both say so wrongly today. (2) Fold back: the master plan's *Future work* gains the netlink alternative from decision 4, anything 8g's gate leaves open, and the dynamic-namespace work decision 6 sends to phase 9. (3) **Phase 7a's fourth review round**, per finding 7 and the operator's 2026-12-25 ruling: it was never answered and its findings are recorded nowhere. Record all six in *Future work* and file as issues the two that are real -- `consider` 1, where a forward zone under `in-addr.arpa` plus a forwarded name inside it would send a PTR upstream, contrary to `docs/dns.md:152`'s "Never forwarded either way", and `doc` 4, where `docs/dhcpv4.md:22-23` says the daemon serves no option outside the seven an operator can configure, which denies the derived options it plainly serves. Fix `doc` 4 here, since it is one false sentence in a page this phase is editing. Add a line to phase 7a's execution notes saying a fourth review arrived after the third round's reply and was answered here, so the record is not left implying three rounds were all of them. Commit subject: "Document a datapath that spans namespaces." |

## Risks and mitigations

| Risk | Mitigation |
|---|---|
| A `setns` on a tokio worker poisons every later task on that worker. It is the one defect in this phase no test would catch, because it depends on which worker a task lands on. | Decision 2 forbids it and 8b's brief repeats the prohibition. The structural defence is better than the rule: the namespace handle's only entry point returns descriptors, so no caller is given a way to run code in the namespace. The management session checks 8b's diff for any `setns` reachable from a runtime context. |
| The upstream-forwarder finding is unverified, and building 8e on a wrong premise would add a `RuntimeProvider` nobody needed. | Decision 9: 8a measures it first and 8e is not written unless the measurement says so. This is phase 6's lesson applied -- three of its decisions were overturned by its own lab. |
| The cheap fix for `facts()` looks right and silently breaks the several-addresses refusal. | Decision 4 states the trap and 8c's brief names it twice, including the line number of the refusal. The management session checks that `interface.rs`'s `NoAddress` and `SeveralAddresses` tests are untouched and still passing. |
| `make test` cannot exercise `setns` at all (`--network none`, `Makefile:82`), so the unit suite can go green over a datapath that does not work. | Exactly what happened in phase 6, where the defect that made the whole phase not work was found only in the lab. Decision 12 splits the namespace thread's protocol from the `setns` call so the protocol is unit-tested; 8h is the exit condition and the plan is not done until it has run. |
| The channel round trip in decision 4 is on the DHCPv4 per-request path and could cost more than the design assumes. | 8g measures it against phase 5's and phase 6's own figures for the same lab rather than in the abstract, and decision 4 has already named the alternative and the condition for taking it. |
| Three networks in two namespaces is still a small number, and Shaken Fist's scale is hundreds. | Honest limitation, stated rather than mitigated. 8g's deliverable is a per-namespace delta and a gate, which is what extrapolates; the lab proves correctness and not scale. Scale is phase 9's, against a real Shaken Fist. |
| Phase 7a's unanswered review contains something worse than the triage suggests. | The management session read all six findings before scoping them into 8i. `consider` 1 is a real isolation gap and is filed as an issue rather than carried; it needs operator write access to reach, so it is not client-reachable. If 8a or 8h turns up anything touching it, it is promoted into this phase rather than left filed. |

## Definition of done

Every item is checkable, and the management session runs it rather
than ticking it.

1. `make test` passes, and the count is recorded in the execution
   notes. Establish the baseline first: phase 7a's notes stop at
   573 while its review replies give 594, so the starting figure is
   itself in doubt and this phase states which it was.
2. `make lint` is clean with `-D warnings`, including the
   standalone `cargo check --frozen -p teneral-store`.
3. `make deny` reports advisories, bans, licences and sources ok
   with `exceptions` still `[]`, and any crate this phase adds is
   recorded -- measured, not predicted. The expectation is zero
   unless 8e needs one, and if 8e adds one it is named here with
   its licence.
4. `pre-commit run --all-files` passes, every hook.
5. No `setns` call is reachable from a runtime context. The check
   is a reading of every call site, recorded in the execution
   notes, not an assertion that it is so.
6. `teneral serve --dhcp-interface eth0` -- a bare name, no
   namespace -- behaves exactly as it did before this phase, proved
   by phases 5, 6 and 7a's daemon tests passing unchanged rather
   than by inspection.
7. A namespace named `.`, `..`, or anything that is not a single
   path component is refused, with the namespace in the message,
   and there is a test per form.
8. A namespace that does not exist is refused at startup, naming
   it.
9. The address and prefix an answer is derived from are read in the
   namespace whose socket received the request, and no caller can
   ask for them any other way. `Interfaces::facts` no longer exists:
   8c found that decision 4, having forbidden the socket route,
   leaves a method that ignores its own receiver's socket with no
   honest implementation, so it was removed rather than fixed and
   the free `facts_of` is reached only from the namespace thread.
   `Interfaces::open()` appears nowhere in the daemon. The
   behavioural proof is 8a(i)'s observed defect -- an `eth0` in root
   and an `eth0` in `ns-gw1`, where the OFFER carried the wrong
   address -- re-run after 8c and carrying the right one; no unit
   test can stand in for it, because in a container holding one
   namespace the right answer and the wrong one are the same value.
10. `interface.rs`'s refusals for an interface with no address and
    for one with several are unchanged in behaviour, and their tests
    are untouched.
11. Two namespaces each holding an interface called `eth0` are
    accepted; the same `<namespace>/<ifname>` pair given twice is
    refused, naming the flag.
12. Every log line and the DNS failure `Label` name the namespace
    as well as the interface.
13. The claim that a namespace changes only `bind_udp` and
    `bind_tcp` is gone from `teneral/src/dns.rs:27-30` and
    `docs/dns.md:1030`, and the phase 6 plan carries a correction
    line rather than a rewrite.
14. A daemon serving three networks loses one network's socket,
    logs it naming interface, namespace and network, and still
    answers on the other two -- as a test and again in the lab.
15. A daemon that stopped because its sockets failed exits
    non-zero; one stopped by SIGINT or SIGTERM exits zero. One test
    each.
16. The lab has run one process serving three networks across two
    namespaces, one of which holds two interfaces on the same
    address, with DHCPv4 and DNS on all three, and
    `docs/linux-bridge-lab.md` records the commands and their
    actual output.
17. A client in each of those networks gets its own network's
    lease, with options 3, 6 and 54 carrying that network's values,
    and a client in one network cannot obtain another's answer.
18. The capability set the lab process actually ran with is
    recorded, measured at uid 1000.
19. The upstream-forwarder question has an answer with the
    measurement that produced it: either the leak, with the fix and
    a lab result showing each network reaching its own resolver, or
    a recorded false alarm.
20. Per-namespace footprint, the request-rate comparison against
    phases 5 and 6, and the store's thread and view count under
    load across three namespaces are all recorded as figures.
21. The backend gate is written as a sentence phase 9 can test
    Shaken Fist's scale against, and no second backend exists.
22. The master plan's phase 8 sketch and
    `PLAN-teneral-implementation-phase-03-binding-store.md:340` no
    longer say this phase builds a second backend.
23. `PLAN-teneral-implementation.md:1293-1316` and
    `ARCHITECTURE.md:134-136` no longer say a namespace holding
    several interfaces is untested, since experiments 6 and 10
    tested it in the root namespace.
24. Experiments 9 and 10 are on `origin/main` in
    `homelab-deployments-lfs`, and this phase's own lab work is
    merged there and recorded in the `Merged` cell, as phases 1 and
    6 were. [Correction, 2026-12-26: experiments 9 and 10 were not
    on `main` when this was written -- phase 7a merged in teneral
    without its lab half -- so they landed alongside 11 to 13 in
    one merge request, `55ac9f6 (!14)`, which is the record for both
    phases' rows.]
25. Phase 7a's six unanswered review findings are each recorded in
    *Future work*; `consider` 1 and `doc` 4 are filed as issues;
    `doc` 4's false sentence at `docs/dhcpv4.md:22-23` is fixed; and
    phase 7a's execution notes say a fourth review arrived and where
    it was answered.
26. No fact about namespaces is stated differently on two pages of
    `docs/`.
27. `docs/` states, in its own paragraph, that a namespace deleted
    at runtime is not detected and why.

## Back brief

Before executing any step, back brief the operator on the plan and
on how the intended work aligns with it.

Two gates inside the phase, each cheap to propose and expensive to
redo:

- **After 8a, before 8b.** The measurements decide whether 8e
  exists at all and confirm the `facts()` defect this phase is
  mostly about. If 8a contradicts decision 4 or decision 9 -- as
  phase 6's lab contradicted three of its decisions -- the plan is
  amended before any Rust is written, not after.
- **After 8g, before 8i.** The backend gate is a sentence a later
  phase is held to, and decision 10 overrides what two existing
  plan documents say. The operator should agree the figure and the
  wording before it is written into the documentation as policy.

## Execution notes

Written as the phase executes, one subsection per step.

### The order the steps ran in

The operator was back briefed on 2026-12-26 (AEDT) and settled three
things. The lab is approved, including deploying the Shaken Fist
instance on `sfcbr` and pushing the lab repository's branch. This
session may push this branch and open its pull request. And the code
steps run **before** the measuring ones, which reverses the order the
step plan gives.

That reordering is a departure from the plan and the reason it is
safe is narrow, so it is written down rather than assumed. 8a was
placed first because phase 6 and phase 7a both had decisions
overturned by their own labs, and the plan says so. What 8a actually
decides is the existence of step 8e: decision 9 holds the DNS
upstream finding unverified and refuses to touch the forwarder until
a measurement says to. Decision 4, which is the one the code steps
rest on, does not depend on 8a at all -- the `facts()` defect was
verified in the management session by reading
`teneral-dhcp/src/datapath/interface.rs:173` and `:252`, where the
free `addresses` function calls `getifaddrs` and the module's own
doc comment says that answers in the calling thread's namespace, and
`teneral/src/dhcp.rs:517`, where it is called for every datagram on a
runtime worker. A measurement would demonstrate that defect, not
discover it.

So the steps run 8b, 8c, 8d, 8f, then the lab steps 8a and 8g, then
8h and 8i, with 8e written only if 8a's measurement calls for it. The
risk accepted is that 8a could contradict decision 4 after 8c has
implemented it; the mitigation is that decision 4 rests on source
that was read rather than on a prediction.

The lab repository's branch `linux-bridge-lab-home-lan`, carrying
experiments 9 and 10, was pushed to `origin` on 2026-12-26 before any
step ran, so that the evidence this plan cites exists somewhere other
than one workstation. It is a branch and not a merge: that repository
takes work through merge requests, and opening one is the operator's.

### 8b: the thread that owns a namespace

Ran as a sub-agent at xhigh effort on opus, per the step table.

The test count went from **594 to 614**, all twenty in the new
module. That also settles the ambiguity the definition of done's
first item records: phase 7a's execution notes stop at 573 while its
review replies give 594, and 594 is what this tree actually ran
before this step.

`setns` is reachable only from the thread body, which is reachable
only through `thread::Builder::spawn`. The management session read
every call site rather than asserting it: the `libc::setns` call is
in a private free function whose only caller is the private thread
body, and the public surface hands back descriptors rather than
running a caller's code inside the namespace. That is the structural
half of the prohibition, and it is better than the rule it replaces.

Three decisions the step table did not dictate were reviewed and
kept. A registry keyed by namespace name, so that two interfaces in
one namespace and both front-ends share a single thread; it holds
nothing network-shaped, which is the invariant that matters, since a
namespace holds several networks that may be numbered identically.
Socket creation moved behind the namespace module, taking the
`socket2` dependency with it from `teneral` to `teneral-dhcp` -- the
daemon's DNS module already imported this crate's datapath for
interface facts before this step, so the layering did not change. And
a synchronous channel rather than an asynchronous one, which keeps
every tokio runtime feature away from the store's dependency graph
and blocks the caller only for a syscall it already blocked for;
whether that round trip is material is 8g's to measure, and decision
4 already names the alternative.

The comment-block ratchet entry for `teneral/Cargo.toml` moved from
`60 22` to `38 19`, which is a tightening and needs no argument.

One item belonging to 8c landed here: the claim at `teneral/src/dns.rs`
that a namespace changes only `bind_udp` and `bind_tcp`. This step
removes the two functions that claim named, so leaving it standing
for a step would have been worse than correcting it early.
`docs/dns.md` and the phase 6 correction line remain 8c's.

### 8g, on 2026-12-26 (AEDT)

Two of this step's premises were wrong and are corrected at their
source in the row above. Phase 5 recorded no DHCPv4 throughput figure
at all, so there was nothing to compare the namespaced arm against;
the step added a `root`-namespace arm of the same binary instead,
which is a better control than a historical number from another
machine would have been. And phase 6's expectation that the
per-network cost would dominate the per-namespace one is reversed:
the per-namespace cost is the only one of the two a resident-memory
reading can see at all.

The first attempt at the throughput comparison was discarded as
invalid. Two sequential runs showed the namespaced arrangement 20%
slower on DNS and 45% slower on DHCPv4; interleaving the arms showed
the host accelerating through the session, which accounted for the
whole effect. Everything quoted is paired, with the order of the arms
flipped between rounds.

The figures the agent reported were single readings from runs of ten
and twelve rounds, and three of the four were restated as medians in
review, in both this repository and the lab's. No conclusion moved,
but one did change direction: on medians the shared namespace thread
and a thread per namespace each take one of the two shapes rather
than the shared thread taking both, which is what "no difference"
looks like when it is measured. The lease-grant figure the gate rests
on, 173 a second, was already exactly the median of its twelve
readings.

The gate's wording was put to the operator before it was written as
policy, as the back brief's second gate requires. Both qualifications
asked about were taken: the write clause now fires only after batching
acknowledgements has been tried, because [the durability
point](../binding-store.md#the-durability-point) already names
batching as the answer to an expensive `fsync` and no other store
escapes the wait; and the per-core read figure is marked as the floor
it is, having come of dividing a reading taken while the load
generator shared the daemon's two cores.

### 8h, on 2026-12-26 (AEDT)

The exit condition, run in the lab against `lbrlab-netns-1798239151` and
written up as experiment 13. One premise of the step's own row was wrong
and is corrected at its source above: with every gateway interface
holding `10.0.0.1/24` -- the condition this lab exists for -- the DHCPv4
options an answer *derives* from the arrival interface are the same value
in all three networks, so three identical option blocks would have proved
nothing. The step made the clause expressible by configuring a distinct
router and domain-name-server per network, which discriminates the
network's own configuration, and left the proof that a derived address is
read in the arrival namespace where it already was: experiment 11, which
had an `eth0` in the root namespace holding a different address
altogether.

The subject was built from this branch's head by `make release` and
digests to the same `d3f3230a…` experiment 12 measured, because the only
commit between the two is documentation. So the before-and-after is
between that binary and experiment 11's `19c43194…`, two code steps
earlier, and not between experiments 12 and 13.

**The leak is closed.** Experiment 11 had all three networks forwarding
out of the daemon's own namespace and reaching one resolver where their
rows named three, and a timeout rather than a fallback when that resolver
was stopped. Experiment 13 forwarded 48 queries, each for a name never
asked before, and the three recording stubs account for all of them: 32
to the resolver inside `ns-gw1`, 16 to the one inside `ns-gw2`, none at
all to the one in the daemon's own namespace -- and with that resolver
stopped altogether, which is what a Shaken Fist node looks like, every
network still answered from its own.

Two things the step measured that the row did not ask for, both cheap and
both worth having. Which namespace each *thread* stands in, read from
`/proc/<tid>/ns/net` against the namespaces' own inode numbers: four
threads in the root namespace and exactly one per served namespace, which
is the prohibition in decision 2 confirmed in the field rather than
argued, and it is the one failure no unit test could catch. And that
losing a network closes that network's *other* sockets too -- destroying
`n2`'s DNS UDP socket left `ns-gw2` holding none of the daemon's, its TCP
listener and its DHCPv4 socket with it, while the other two networks went
on answering both protocols.

Nothing in teneral changed. No code defect was found, nothing in `docs/`
was falsified, and the capability set `docs/dhcpv4.md` and `docs/dns.md`
already state was confirmed as six rows at uid 1000 rather than
contradicted. Two rig lessons were added to the lab's *Gotchas*: that
`getpcaps` asked about a wrapper reports an empty set for a daemon that
holds three capabilities, which cost a reading; and that `dhclient` under
Debian's AppArmor profile cannot write a lease file outside it and does
not fail when it cannot, which looks like a client that got no lease.


### The lab half, on 2026-12-26 (AEDT)

The lab work merged as `homelab-deployments-lfs 55ac9f6`, merge request
!14 on the private GitLab, and the branch it came from is deleted in both
places. Definition of done 24 had assumed experiments 9 and 10 were
already on `main`; they were not, because phase 7a closed with its lab
half unlanded, so one merge request carries five experiments across two
phases. Phase 7a's `Merged` cell now names it. Phase 8's cell is left for
this phase's own close-out to fill, which is the only point at which
teneral's merge commit is knowable, and the master plan now says in prose
that `!14` is the record for both rows so that close-out does not drop
it.
