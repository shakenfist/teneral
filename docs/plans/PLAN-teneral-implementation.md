# Teneral: implementation

## Prompt

Before responding to questions or discussion points in this
document, explore this repository thoroughly. Read the relevant
files and ground your answers in what they actually say. Do not
speculate about the repository when you could read it instead.
Flag any uncertainty explicitly rather than guessing.

This repository holds `teneral`: a single daemon that answers a
request from an identified client arriving on a known interface
with content determined by that client's identity. DHCP, DNS,
TFTP and eventually instance metadata are front-ends over one
binding store. It exists to replace the one-dnsmasq-per-network
deployment model, and to be half of a home IPAM.

Consult `AGENTS.md` for the conventions and the invariants that
are not visible in the code, and `ARCHITECTURE.md` for the shape
of the system. `PUSH-AUDIT.md` is the pre-push review runbook
that every plan's final phase runs.

Four things make planning here different from planning in an
ordinary service, and all four should shape any plan written
from this template:

* **A wrong answer is silent.** Nothing here returns an error to
  a user. A duplicated lease, a stale reservation or a name
  answered from the wrong network produces a client that cannot
  reach anything, hours later, with no stack trace. Plans state
  how a change would be *detected* in the field, not only how it
  is tested.
* **Cross-network isolation is the core security property.** The
  daemon deliberately holds every network's bindings in one
  process, which is the whole point and also the whole risk.
  Two tenants may legitimately use the same address. Any change
  that touches lookup, dispatch or the binding store says what
  keeps one network's answers out of another's, and the eventual
  metadata front-end serves credentials, so a cross-network leak
  there is a credential leak.
* **The input is hostile and unauthenticated.** Every byte of a
  DHCP or DNS request arrives from an unauthenticated client on a
  network segment. Rust removes the memory-safety class but not
  the logic class: a parser that trusts a length, a lease table
  that trusts a client identifier, or an option encoder that
  trusts its own arithmetic are all still reachable.
* **No GPL code may be copied in.** dnsmasq is GPL-2/3 and
  Technitium DNS Server is GPL-3; this repository is Apache-2.0.
  Reading either to build a work list is fine. Behaviour that no
  RFC specifies is derived by observing a running dnsmasq, not by
  reading its source, and `docs/provenance.md` records which RFC
  or which observed-behaviour test each behaviour came from. A
  plan that adds behaviour says which it is.

<!-- shared-block: plan-file-conventions v3 -->
Plan file conventions (shared block; do not edit -- the canonical
copy lives in shakenfist/development at
`templates/shared-blocks/plan-file-conventions.md`):

- All planning documents live in `docs/plans/`.
- A phase is planned in detail either in a file of its own or as a
  prose section of the master plan. Both are allowed, and a
  repository that prefers sections says so once, in a paragraph
  above the table in `docs/plans/index.md`, rather than in every
  plan. A phase file is named for its master plan, sits in the same
  directory as it, and appends `-phase-NN-descriptive` before the
  `.md` extension.
- Either way the master plan tracks every phase, in order, in one
  table under its Execution section. `Merged` is last, and the push
  audit is the last row, for the reasons given in
  `plan-push-audit-phase`. The `Plan` column names the phase file,
  so it is present with phase files and absent with sections --
  there is no file to name:

  | Phase | Plan | Status | Merged |
  |-------|------|--------|--------|
  | 1. Schema migration | PLAN-thing-phase-01-schema.md | Not started | |
  | 2. Public API | PLAN-thing-phase-02-api.md | Not started | |
  | 3. Push audit | - | Not started | |

  Or, where the phases are sections and there is no file to name:

  | Phase | Status | Merged |
  |-------|--------|--------|
  | 1. Schema migration | Not started | |
  | 2. Public API | Not started | |
  | 3. Push audit | Not started | |

  A plan that tracks its phases in prose alone, with no table,
  records each landing as the `Merged:` line in that phase's own
  section, which is the form `plan-push-audit-phase` describes.
  Where `plan-phase-landing` says `Merged` cell, that line is the
  cell.

- One commit per logical change, and at minimum one commit per
  phase. Unrelated changes are not batched into a single commit.
  Each commit is self-contained: it builds, passes tests, and has
  a message explaining what changed and why.
<!-- shared-block-end -->

**In this repository.** Plans live in `docs/plans/`, and detailed
planning gets one phase file per phase, named for its master plan.
The block above leaves that choice to the repository, and this
project is large enough to want phase files. The plan index is
`docs/plans/index.md`.

## Situation

The daemon has not been built. Phase 2 built everything around it
-- the Cargo workspace and its panic lints, the Docker build image
and the `Makefile` that is the only way `cargo` ever runs, the
licence gate, two-tier CI and the differential rig skeleton -- and
phase 3 built the layer under it, the binding store, as the
`teneral-store` crate. The binary itself still does nothing but
print its version: nothing in the tree speaks DHCP, DNS or an API.
What follows are the
measurements taken on 2026-11-21 that the plan rests on; a later
phase that finds one of them wrong should say so here rather than
quietly working around it.

**dnsmasq is large, and almost none of it is used.** The upstream
tree at `10fbc39` is 47,890 lines of C across 48 files, with 286
options documented in `dnsmasq.8` and roughly 120 RFCs referenced
from the source. Where those lines go:

| Subsystem | Lines | Wanted? |
|-----------|-------|---------|
| Plumbing (event loop, netlink, sockets, logging, allocation) | 10,287 | Rewritten, not ported |
| DNS core (forward, rfc1035, cache, domain-match, edns0) | 10,428 | Mostly from `hickory` |
| Config/option parser (`option.c`) | 6,360 | **None** -- there is no config file |
| Optional integrations (dbus, ubus, ipset, nftset, conntrack, lua, auth zones, bpf, tftp) | 6,265 | TFTP only |
| DHCPv4 (rfc2131, dhcp, dhcp-common, lease) | 6,970 | Yes -- the substance |
| DHCPv6 + RA/SLAAC (rfc3315, radv, dhcp6, slaac) | 4,649 | Out of scope for this plan |
| DNSSEC (dnssec, crypto) | 2,931 | Never |

**The consumers use a couple of dozen directives between them.**
Shaken Fist's `managed_executables/dnsmasq.py` emits 14:
`domain-needed`, `bogus-priv`, `no-hosts`, `no-resolv`,
`filterwin2k`, `port=0`, `pid-file`, `interface`,
`listen-address`, `domain`, `local=`, `dhcp-leasefile`,
`dhcp-range=...,static`, `dhcp-option`, `dhcp-hostsfile`. Note
`port=0`: Shaken Fist usually disables DNS entirely. Neutron's
`agent/linux/dhcp.py` emits 23, adding `bind-dynamic`,
`addn-hosts`, `dhcp-optsfile`, `dhcp-match`, `dhcp-userclass`,
`dhcp-option-force`, `dhcp-lease-max`, `dhcp-broadcast`,
`local-service`, `bridge-interface`, `server` and the log flags.
The union is roughly 28 of 286.

**Shaken Fist does not use Open vSwitch at all.**
`shakenfist/network/bridged_vxlan_network.py` builds Linux
bridges, vxlan devices and veth pairs, and moves the inner veth
into a per-network namespace (`ip link set ... netns`,
`ip netns exec`). Any datapath that assumes OVS does not apply to
it.

**Neutron's flow-based DHCP is opt-in, so the problem is live.**
`neutron/conf/agent/agent_extensions_manager.py` declares the
extension list `default=[]`, and the `dhcp` L2 extension is only
an available entry point in `setup.cfg`. The default ML2/OVS
deployment therefore runs `neutron-dhcp-agent`, which runs one
dnsmasq per network per agent, each in its own `qdhcp-<net-id>`
namespace. ML2/OVN is a different driver with its own native DHCP
(`put_dhcp_opts`), so deployments that moved to OVN do not have
this problem -- which means the population that still has it is
precisely the large non-OVN one.

**The Rust ecosystem covers the DNS third and the DHCP wire
format, with licences that fit.** Measured against the crates.io
API on 2026-11-21:

| Crate | Version | Licence | Use |
|-------|---------|---------|-----|
| `hickory-proto` / `-resolver` / `-server` | 0.26.3 (2026-09-10) | MIT OR Apache-2.0 | The DNS front-end |
| `dhcproto` | 0.15.0 (2026-05-19) | MIT | DHCP parse/encode only; no server |
| `dora-dhcp` | 0.1.0 (2022-10-23), 1,537 downloads | MPL-2.0 | Reference only -- stale, and the licence is not ours |
| `toe-beans` | 0.12.0 | LGPL-2.0-only | Rejected on licence |

Hickory's 2026 advisory record is in its DNSSEC validator
(non-IN records skipping verification, NSEC3 closest-encloser
matching on hash alone, an unbounded loop). That is a reason to
leave DNSSEC switched off rather than a reason to avoid hickory,
but it is also the clearest available evidence for why this
project should never write its own validator.

**A lab exists as code, and it is the wrong lab.**
`playbooks/ovs-lab-debian-13.yml` in
`~/src/private/homelab-deployments-lfs` was built for the
adjacent question and deployed on 2026-11-08 (identifier
`ovslab-1794115958`). It settled that flows alone cannot answer
DHCP, that an access port's VLAN tag is invisible in table 0, and
that a pure-flow ARP responder works. The deployment is gone --
that namespace is no longer in `sf-client namespace list`
(checked 2026-11-21) -- and its experiments 3, 5 and 6 are
unrun, which is the same fact twice: a lab that does not outlive
the session that deployed it takes its unrun experiments with it.
But it is built on OVS, and no consumer of teneral uses OVS, so
its endpoint tooling is reusable and its bridge is not.
Experiment 6's unrun second half -- serving two overlapping
`10.0.0.0/24` networks from one dnsmasq and watching it fail --
is the measurement that justifies this entire plan. Phase 1b has
now taken it, in the Linux-bridge lab rather than this one, and
it came out narrower than this section assumed: dnsmasq
distinguishes the two networks perfectly well when told to, and
fails on the lease table instead. See phase 1's Findings.

**The closest prior art is GPL.** Technitium DNS Server is
authoritative and recursive DNS plus a multi-network DHCP server
plus a web console running on its own documented HTTP API, and it
creates a DNS record when a device takes a lease. It is GPL-3.0.
It is the right thing to study for API shape and the wrong thing
to copy from, exactly like dnsmasq.

## Mission and problem statement

Build a single daemon that answers a request from an identified
client arriving on a known interface with content determined by
that client's identity, and that serves many networks from one
process. DHCP, DNS and later TFTP and HTTP metadata are
front-ends over one binding store; the store is keyed by network
from the first commit, which is the thing dnsmasq cannot do and
the reason this is worth building. Measured in phase 1b: one
dnsmasq cannot hold a lease of `10.0.0.50` for one network and a
lease of `10.0.0.50` for another at the same time, because its
lease table and its lease file have no network dimension. It is
not that it cannot tell the two networks apart, and not that one
process cannot hold both sockets; both of those turned out to be
possible. Configuration arrives through
an API rather than a file. The first consumer is a home IPAM
deployment, because it is the smallest path to something useful
and the most demanding test of the API; Shaken Fist and Neutron
come after, because they add namespaces and overlapping address
space on top of a design that should already work without them.

The order is deliberate and is the main thing this plan asserts.
Leading with Shaken Fist would mean building the hardest datapath
first, against a consumer that disables DNS, and discovering the
API's shape from a single programmatic client that writes a
hosts file and parses a lease file to police it. Leading with
home IPAM means DNS is exercised from
the start, the API is driven by a user interface that wants to
read and write everything, and the whole thing runs daily on a
network whose owner will notice when it is wrong.

**This plan does not cover:** DHCPv6, router advertisement or
SLAAC (Neutron needs them, home IPAM mostly does not, and they
are 4,649 lines of dnsmasq's problem); DNSSEC validation, now or
ever; any flow-based or OVS datapath; and dnsmasq
configuration-file compatibility, which was considered and
rejected -- it would have signed this project up for 286
directives and for reproducing an option grammar that is the one
part of dnsmasq where "interface compatibility" is a judgement
call rather than a settled one.

## Open questions

Each carries the decision the plan takes by default if nobody
answers, so that no phase blocks waiting for one.

1. **Control-plane transport: HTTP REST, or protobuf over a Unix
   domain socket?** **Resolved 2026-11-25, for the default and
   against phase 1e's recommendation: protobuf over a Unix
   socket.** The reasoning each way is below and is kept, because
   the recommendation was argued at length and the ruling is
   better understood against it than alone.
   Phase 1e was asked to decide it with the API design note.
   *Default: protobuf over UDS*, matching `ryll` and Shaken Fist,
   on the grounds that the control plane is local-only and needs a
   cheap streaming channel for watch/subscribe. The thing that
   would overturn it was first written here as the home IPAM user
   interface not being able to speak to a UDS, and that is not
   the argument: phase 1e found that a reverse proxy bridges a
   browser to a Unix socket for nothing, so long as what is on
   the socket is HTTP. The real objection is that a proxy
   bridging a browser to protobuf must *translate*, and so holds
   a second implementation of cross-network scoping in the
   component least likely to be tested with two networks. Phase
   1e therefore recommends HTTP with JSON bodies on the Unix
   socket, keeping the socket and discarding the encoding. The
   operator ruled against that on 2026-11-25 and phase 4 builds
   protobuf on the socket, which means the project takes the cost
   the recommendation was written to avoid rather than discovering
   it later: something must translate for the browser, and that is
   now the home IPAM's own binary in its own repository, linking
   teneral's client rather than holding a second model of the
   resources. Two smaller debts come with it -- the browser's free
   reconnect is gone, so the cursor bookkeeping is written once in
   teneral's client crate, and the store's engine-built JSON event
   state is parsed and re-encoded as a typed message on the way
   out. All three are carried as work in
   [the phase 4 plan](PLAN-teneral-implementation-phase-04-control-api.md),
   and `docs/api-design.md` records the ruling at each place it
   states the recommendation. The encoding
   matters much less than the watch/subscribe primitive, which
   is required either way -- though not for the reason first
   written here. Shaken Fist does not learn an address from
   DHCP: it chooses the address and writes it into a hosts file,
   with the range in `static` mode
   (`managed_executables/dnsmasq.py`, `_enumerate_leases` and
   `dhcphosts.tmpl`). It reads the lease file to *police* that --
   `_remove_invalid_leases` hunts an unexpired lease held by an
   unauthorised MAC and repairs it by killing dnsmasq and
   deleting the file. So what is missing is not discovery but any
   way to ask the server what it believes, to be told when that
   changes, or to correct it without killing it. Phase 1e
   established this by reading the code; see `docs/api-design.md`.

2. **Is it Rust?** *Default: yes*, per the operator's
   instruction, and the plan is written on that basis. Phase 1d
   is the only place this is revisited, and only on evidence:
   `hickory` unable to serve authoritative local names alongside
   forwarding, `dhcproto` unable to build a conformant OFFER, or
   no workable path to sending a frame to a client that cannot
   yet answer ARP. Absent one of those, Rust stands.

3. **Where does the user interface live?** ~~*Default: its own
   repository.*~~ **Resolved 2026-11-21, against the default:**
   the daemon serves a simple web interface itself, built from the
   `sfui` design system vendored into its static assets, alongside
   the REST API, with both behind an authenticating reverse proxy
   doing OIDC -- the arrangement the `private-ci` conductor
   dashboard already runs.

   The default existed to stop the interface acquiring a
   privileged back door into the store. That risk does not go
   away by being in one repository, so the protection is restated
   as a rule instead of a repository boundary: the web interface
   gets no API surface of its own, and every byte it shows arrives
   over the same endpoints, with the same network scoping, as any
   other client's. `docs/api-design.md` carries it, and a handler
   that exists only for the UI is the thing to reject in review.

   **Amended 2026-11-23.** This repository is teneral's core
   libraries, and the home IPAM becomes its own repository once it
   is complete -- a separate product that happens to use teneral
   underneath. The resolution above still holds, with one word
   changed: the binary that serves the web interface is the IPAM's,
   built from these libraries, rather than this repository's. The
   split strengthens the rule rather than reopening it, because a
   user interface in another repository cannot reach the store even
   by accident: it has no access to the crate. The IPAM's name is
   not settled. `tinyipam` was proposed; `skep` was offered as an
   alternative, on the grounds that "tiny" is a promise a project
   with DNS, a web interface, OIDC and packaging will outgrow, and
   that the ecosystem's names are words rather than categories.
   Nothing in phases 3 to 6 depends on the answer.

4. **Does an OVS or flow-based front-end ever get built?**
   *Default: no.* It would serve only Neutron's non-default
   `dhcp` L2 extension, and OVN already occupies that design
   space. Revisit only if a consumer appears that cannot use a
   socket.

5. **One storage backend or two?** *Default: SQLite behind a
   trait*, chosen for the home case, with the trait existing from
   phase 3 so that phase 8 can measure whether Shaken Fist's
   scale needs something else rather than guessing now. The risk
   being accepted is that a trait designed against one backend
   usually fits only that backend; phase 8 should expect to
   change it.

6. **IPv6.** *Default: out of this plan.* It is the obvious
   follow-on master plan and the obvious reason Neutron would
   decline to adopt teneral, so phase 9 should record what
   Neutron would still need.

## Execution

Phase files are written one at a time, as each phase is reached,
rather than up front: phase 1's findings are expected to change
phases 3 and 5, and a phase file written today would be fiction
by the time it was executed.

| Phase | Plan | Status | Merged |
|-------|------|--------|--------|
| 1. Research spikes | [PLAN-teneral-implementation-phase-01-research-spikes.md](PLAN-teneral-implementation-phase-01-research-spikes.md) | Complete | `homelab-deployments-lfs 658caab (!12)`, teneral `fa77a8e..1337e79` |
| 2. Repository foundations | [PLAN-teneral-implementation-phase-02-foundations.md](PLAN-teneral-implementation-phase-02-foundations.md) | Complete | teneral `482edf7..8fa1b4b` |
| 3. The binding store | [PLAN-teneral-implementation-phase-03-binding-store.md](PLAN-teneral-implementation-phase-03-binding-store.md) | Complete | teneral `a6189fc..190425f` |
| 4. The control API | [PLAN-teneral-implementation-phase-04-control-api.md](PLAN-teneral-implementation-phase-04-control-api.md) | Complete | teneral `14dce3a..5a2ef38` |
| 5. DHCPv4 front-end | [PLAN-teneral-implementation-phase-05-dhcpv4.md](PLAN-teneral-implementation-phase-05-dhcpv4.md) | Complete | teneral `c2cfacc (#1)` |
| 6. DNS front-end | [PLAN-teneral-implementation-phase-06-dns.md](PLAN-teneral-implementation-phase-06-dns.md) | Complete | teneral `2ad0f29 (#7)`, `homelab-deployments-lfs 3b94326 (!13)` |
| 7a. Teneral for a home LAN | [PLAN-teneral-implementation-phase-07a-home-lan.md](PLAN-teneral-implementation-phase-07a-home-lan.md) | Complete | teneral `a782554 (#22)`, `homelab-deployments-lfs 55ac9f6 (!14)` |
| 7b. Home IPAM v1 (`skep`) | PLAN-teneral-implementation-phase-07b-skep.md | Proposed | |
| 8. Namespace datapath | [PLAN-teneral-implementation-phase-08-netns-datapath.md](PLAN-teneral-implementation-phase-08-netns-datapath.md) | In progress | |
| 9. Shaken Fist integration | PLAN-teneral-implementation-phase-09-shakenfist.md | Proposed | |
| 10. Generic content front-ends | PLAN-teneral-implementation-phase-10-content.md | Proposed | |
| 11. Push audit | - | Proposed | |

Phases 1 to 7a are complete. The first two said that they were the
only ones that would be scheduled, because the operator had other
projects in flight and had said this one should not proceed past
the prototype until those were further along; he resumed it on
2026-11-23. Phase 5 was planned on 2026-11-26 and its survey found
that the store held none of the configuration a DHCPv4 answer needs;
it merged on 2026-11-28 as `c2cfacc`, the merge commit of the
repository's first pull request, and phase 6's first commit is what
recorded that -- the `Merged` cell holds the commit that landed the
phase, which nothing inside the phase can name. Phase 6 was planned
on 2026-11-29; its survey found that the store holds no zones, that
nobody has measured the reference implementation's DNS side, and
that the name a DHCP client asks for is parsed and discarded. It
merged on 2026-11-30 as `2ad0f29`, with the lab measurements it
rests on landing separately as `homelab-deployments-lfs` `3b94326`;
both are in its `Merged` cell for the reason phase 1's are, which
is that a phase whose measurements live in another repository is
not recorded by the commit in this one alone.
Phase 7 was split into 7a and 7b on 2026-11-30, for the reason
7a's own file gives in full. Phase 7a was planned on 2026-11-30 and
merged on 2026-12-01 as `a782554`, the merge commit of pull request
22, after three rounds of review recorded in its own file. A fourth
automated review arrived on that pull request after the third
round's reply and before the merge, and nothing answered it; its
findings are recorded and dispositioned in phase 8, which is where
they were found. Phases 7b and 9 to 11 remain `Proposed` rather
than `Not started`, which is the honest status and should not be
promoted to make the table look busier.

Phases 2, 3 and 4 all landed on `develop` without a pull request,
because the repository did not yet exist on GitHub when they ran -- it
was pushed on 2026-11-27, after phase 4 -- so their `Merged` cells carry a
`first..last` range rather than a pull request number. Phase 3's
range was left open-ended by its documentation step, which could not
name the commit it was itself about to become, and is closed here at
`190425f`. As in phases 1 and 2, the commit that closes a range sits
outside the range it records: the range names the phase's content,
and the bookkeeping that closes it cannot be inside itself. Phase 4
is recorded the same way, from the commit that carried the
operator's transport ruling to the one that recorded its definition
of done. Neither phase had a CI run; each step was reviewed
by the management session reading its diff, which was the only
check.

### Phase 1: Research spikes

The gating phase. Its job is to take three measurements and
answer one question, and to do so before any Rust is written. If
1b and 1c come out the wrong way, there is no project: 1b is the
evidence that one dnsmasq cannot do what we want, and 1c is the
evidence that one process can. 1b has been run, and the evidence
is the lease table rather than the socket layer -- which narrows
the claim without weakening it, since a lease table with no
network dimension is precisely what this project replaces.

Most of this phase lands in `homelab-deployments-lfs`, not here.
Under the `plan-push-audit-phase` block above, each such landing
records `<repo> <sha> (#pr)` in the `Merged` column and is
audited against that repository's default branch as part of the
pull request that lands it. A phase that landed elsewhere and
recorded nothing is the failure mode to watch for, because this
repository's own diff will look clean.

Nothing in this phase runs on the workstation. Every experiment
runs in a Shaken Fist instance on `sfcbr`, for the reason the
operator gave: creating namespaces, bridges and raw sockets on a
machine we depend on is a way to break it. The instance is
created and torn down by playbook, as every other lab in that
repository is.

| Step | Effort | Model | Isolation | Brief for sub-agent |
|------|--------|-------|-----------|---------------------|
| 1a | high | opus | none | Write `playbooks/linux-bridge-lab-debian-13.yml` and `roles/linux_bridge_lab` in `~/src/private/homelab-deployments-lfs`, as a sibling of the existing `ovs-lab-debian-13.yml` and `roles/ovs_lab`. Read that playbook and `docs/ovs-lab.md` first, and read `AGENTS.md`. (That file's "reuse, not duplicate" rule is about copying logic out of the three public shakenfist repositories into the private overlay, not about two of this repository's own roles resembling each other -- but adapting the endpoint helper that creates `ns-<name>` namespaces with veth pairs, rather than rewriting it, is right on its own merits.) Differences from the OVS lab: two **Linux** bridges rather than one portless OVS bridge, no VLAN tags and no OpenFlow, four endpoints in two groups of two, and the two groups deliberately sharing `10.0.0.0/24` with each group's gateway at `10.0.0.1/24` -- which is Shaken Fist's topology from `bridged_vxlan_network.py`, veth-into-netns and all. Note that a gateway confined to its own namespace cannot produce 1b's measurement, because a dnsmasq in one namespace cannot see the other network at all; the phase file's decision 1 resolves this by moving the gateway between the root namespace and a per-network one with a helper. The bridges stay portless for the reason the OVS lab's header gives: enslaving the instance NIC cuts the address Ansible is connected over. Install `dnsmasq-base` (not `dnsmasq`), `python3`, `tcpdump`, `dhcpcd` or `udhcpc`, and a venv with `scapy`. Write `docs/linux-bridge-lab.md` in that repository stating the topology, the tools and the experiments, following the shape of `docs/ovs-lab.md`. `playbooks/teardown.yml` is already identifier-generic, so it needs no change. |
| 1b | high | opus | none | In the 1a lab, take the baseline measurement that justifies the project, and write it up in that repository's `docs/linux-bridge-lab.md`. Three things, each with the command and its actual output recorded: (i) run one dnsmasq serving one of the two `10.0.0.0/24` networks and confirm a client in that namespace gets a lease; (ii) attempt to serve **both** overlapping networks from that single dnsmasq process and record exactly how it fails -- the error, or the wrong answer, or the interface it refuses to bind; (iii) SIGHUP a running dnsmasq and record which files it re-reads and which it does not (expected: `--dhcp-hostsfile` yes, `--dhcp-range` no) and capture a copy of its lease file format. This is observation of a running program, not source reading: that distinction is the whole provenance story, so the write-up says so and cites no dnsmasq source line. |
| 1c | high | opus | none | The gating experiment, in the 1a lab. Prove that ONE process can serve BOTH overlapping `10.0.0.0/24` networks, by creating one socket per network inside that network's namespace and keeping them all in a single process. Python is the right language here -- `os.setns()` exists in 3.12+, the lab has 3.13, and the kernel semantics under test are language-independent, so Rust would add a toolchain for no information. Specifically: hold an fd per netns, `setns()` to each in turn, create and bind a UDP socket on `10.0.0.1:67` in each, `setns()` back to the original namespace, then prove all sockets still serve their ORIGINAL namespace after the process has moved away -- that last part is the actual question, not whether bind succeeds. Then answer a DHCP DISCOVER from a client in each namespace and confirm each gets its own network's answer. Record whether `SO_BINDTODEVICE` and `IP_PKTINFO` are needed in addition, and what happens on the reply path to a client with no address yet (expect to need `AF_PACKET` and a hand-built frame -- dnsmasq's `send_via_bpf` exists for the BSD form of this problem and the Linux form is `AF_PACKET` in `dhcp.c`). Write the finding and the script into `docs/linux-bridge-lab.md`. A negative result here is a project-ending finding and should be reported as loudly as a positive one. |
| 1d | high | opus | none | The Rust viability check, and the only place the language decision is revisited. In a throwaway Cargo project (Docker, per the operator's preference for not installing Rust toolchains on the host -- follow the `ryll`/`instar` pattern), establish four things and write them up in `docs/plans/PLAN-teneral-implementation-phase-01-research-spikes.md` in THIS repository: (i) can `hickory-server` 0.26.3 serve a small authoritative zone for local names AND forward everything else upstream, in one process, with DNSSEC off; (ii) can `dhcproto` 0.15.0 parse a real DISCOVER captured in 1b and build an OFFER that a real client accepts; (iii) can Rust send a DHCP reply to a client that cannot yet answer ARP, via `AF_PACKET` with a hand-built Ethernet/IP/UDP frame, and what privilege that needs; (iv) does `cargo deny check` over the resulting dependency tree report any GPL or AGPL crate. Any of (i)-(iii) failing is evidence to reconsider Rust and must be reported as such rather than worked around. |
| 1e | high | opus | none | Write the API design note as `docs/api-design.md` in this repository, and resolve open question 1. Read Technitium DNS Server's `APIDOCS.md` for API shape only -- it is GPL-3.0, so this is a study of an interface, and no text or code is copied. Then specify: the resource model over the binding store (networks, interfaces, client identities, bindings, leases, content blobs), the watch/subscribe primitive and its delivery semantics on reconnect, how a client learns the address a given instance was assigned (Shaken Fist assigns it rather than learning it, and parses the lease file only to police the result), the authentication model, and the transport decision with its reasoning. State explicitly what a browser-based UI needs, because that is the argument against UDS. Recommend one transport and say what would change the recommendation. |

Exit condition: 1b and 1c have been run and written up with their
actual output; 1d has a go or no-go on Rust with evidence; 1e
recommends a transport. Phase 2 does not start until the operator
has read the findings, because a no-go on 1c changes the project
rather than the phase.

### Phases 3 to 10

These are sketched rather than planned, because phase 1 was
expected to change them. Each gets its own phase file, written
when it is reached, by `/next-phase`.

Phase 2 was sketched here and is now complete; its own file is the
record of what it shipped and why. In summary: the Cargo
workspace with `unwrap_used = "deny"` inherited by every crate,
the Docker build image and the `Makefile` that is the only way
`cargo` is ever invoked, `clippy.toml`, `deny.toml` and the Rust
`pre-commit` hooks, two-tier CI with the merge-queue gates, a
scheduled supply-chain lane, CodeQL, the
`release-automation-rust` and `review-tracking` templates, and the
differential rig skeleton. Three things it did not do, each for a
stated reason: the GitHub side of either template, which needed a
repository that did not yet exist; a crate split, which would
prejudge phases 3 and 4; and any dnsmasq run by the rig, because
the lab is the only lawful place dnsmasq runs and phase 5
redeploys it.

- **Phase 3: The binding store.** The layer everything else is a
  projection of: `(network, interface) x client identity -> facts`,
  where identity is the union of MAC, client-id, DUID/IAID,
  user-class and vendor-class, and facts are addresses,
  hostnames, lease state, options and arbitrary content blobs.
  SQLite behind a trait. The lease lifecycle and its durability
  point. Two-network tests from the first commit. This sketch
  predates `docs/api-design.md`, which phase 1e wrote: its
  *What this asks of the storage layer* section makes five
  numbered demands that this sketch does not mention and that are
  most of the phase's cost. The phase file is written against
  that document rather than against this paragraph.

  Now complete, and its own file is the record. In summary: the
  `teneral-store` crate, SQLite behind two asynchronous traits over
  threads the store owns, holding networks, attachments, address
  ranges, bindings and leases with the event log that gives the
  cursor its total order; the lookup and its precedence; the lease
  lifecycle with the commit before the acknowledgement; the
  snapshot, the history and its bound; and the three diagnostics.
  `docs/binding-store.md` describes it without a plan in hand. Two
  things the sketch promised that it did not ship, each
  deliberately: the arbitrary content blobs, deferred to phase 10
  with the front-end that serves them, and zones and records,
  deferred to phase 6 -- a resource whose requirements are known
  only to its consumer is a migration waiting to happen. Tokens
  wait for phase 4 for the same reason.
- **Phase 4: The control API.** The transport, CRUD over the
  store, watch/subscribe, authentication.

  Now built, and its own file is the record. In summary: the
  `teneral-api` crate -- a protobuf schema, a server over any
  binding store, and the client a consumer links -- on one Unix
  socket, with the `teneral` binary a daemon around it; the five
  resources the store holds, the three ways a consumer learns an
  address, and the watch primitive in full, with its snapshot, its
  in-sync marker, resume, three named resyncs, a heartbeat that
  carries what the stream was delivered and not what the store has
  reached, and disconnection of a reader that falls behind. Four
  things changed on the way, each a ruling or a finding rather
  than a refinement. The transport is not the one phase 1e chose:
  the operator ruled for protobuf on 2026-11-25, which is open
  question 1 above. There is one socket and `admin` is a capability
  on a token rather than a second socket, so the strongest boundary
  in the design is a comparison in the code, held by an exhaustive
  capability decision, a subset rule the store enforces on minting,
  and a refusal test per operator operation. Every mutating store
  method now takes the actor that made the write. And minting an
  epoch is an operation, while detecting a restore was considered
  and declined; see *Future work*. `docs/control-api.md` describes
  it without a plan in hand.
- **Phase 5: DHCPv4 front-end.** The socket datapath without
  namespaces. DISCOVER, REQUEST, ACK, NAK, RELEASE, INFORM.
  Static reservations and dynamic pools. Option encoding. The
  `AF_PACKET` reply path from 1d. Differential cases for
  everything wire-visible.

  Now built, and its own file is the record. In summary: the
  `teneral-dhcp` crate, in three layers -- the wire, the decision
  against the store, and the sockets -- served by `teneral serve
  --dhcp-interface`, with a lease time on the network, a daily
  sweeper, and the debugging client widened to reach every operation
  in the schema. It answers DISCOVER, REQUEST, DECLINE, RELEASE and
  INFORM with the nine options a client that asks for nothing was
  measured receiving, and it served two overlapping networks from one
  process as an unprivileged uid in the lab. Things that changed on
  the way, each a finding rather than a refinement: the store held
  none of the configuration an answer needs, so the lease time became
  a column and everything else is derived from the arrival interface;
  the namespace for an interface in no namespace is `root` and not
  `/`, which the store refuses; the build container can bind a
  privileged port and cannot open an `AF_PACKET` socket, which
  reversed a premise of the plan; and the replacement was found
  emitting replies a conforming receiver is told to discard, which are
  now padded to the BOOTP minimum. The rig compares field by field
  against a configuration the case carries. `docs/dhcpv4.md`
  describes it without a plan in hand, including the limits its
  parser imposes.
- **Phase 6: DNS front-end.** `hickory`: authoritative for local
  names, forwarding for the rest, forward and PTR records
  registered from DHCP leases, and the equivalents of
  `domain-needed`, `bogus-priv` and `local=`. DNSSEC stays off.

  Now built, and its own file is the record. In summary: the
  `teneral-dns` crate, a `ZoneHandler` over the binding store rather
  than a zone kept in memory, so a query is a store read and there is
  no cache in the front-end to go stale; one catalog per network, with
  the socket a datagram arrived on as what picks it and one forwarder
  and one resolver cache per network, never shared. The store gained
  zones, static records and upstream resolvers, and the control API
  the thirteen operations over them; a DHCP client may now ask to be
  named, where its network says so; and the differential rig speaks a
  second protocol. It serves UDP and TCP on the interfaces `teneral
  serve --dns-interface` names, as an unprivileged uid holding
  `CAP_NET_BIND_SERVICE` alone, which is one capability less than the
  DHCPv4 front-end needs. The lab ran it for two overlapping networks
  from one process, each client getting its own network's answer.

  The order was the reverse of phase 5's, and that is what the phase
  turned on: nothing about the reference implementation's DNS side had
  ever been measured, so the lab came first and produced nineteen
  rows -- and then contradicted three of this phase's decisions. The
  reference gives a contested client name to the newcomer and
  dispossesses the incumbent silently, which is a name-hijack
  primitive, so teneral keeps the incumbent's name and the rig asserts
  the difference. A denial from a domain the reference merely serves
  locally carries neither the `aa` bit nor an SOA, which teneral does
  not copy, because a teneral zone is a declared zone. And the TTL
  split -- nothing cacheable for a name projected from a lease, the
  zone's TTL for one an operator wrote -- turns out to be supported by
  no measurement at all, so it is documented as teneral's own policy
  with the revocation argument that justifies it. Other findings:
  three store tables and three migrations where the sketch assumed
  records already existed; a reverse index the store had no way to
  answer a reservation's PTR without; a serial that is derived and so
  can go backwards; an Extended DNS Error the library cannot emit; and
  the defect that made the whole phase not work, which only the lab
  could find -- two served interfaces holding the same address need
  `SO_BINDTODEVICE` before they bind, and the build container has one
  interface.

  Four things it deliberately did not do. DNSSEC, which is absent from
  the dependency tree rather than switched off, and with it DNS over
  TLS, DNS over HTTPS and QUIC, so no TLS stack or crypto provider
  entered the tree. AAAA and `ip6.arpa`, per open question 6 -- but an
  AAAA query for a name a zone holds is answered NODATA rather than
  NXDOMAIN, which is a test rather than an omission. Zone transfer, in
  either direction. And a cache in front of the store, which the
  measurement supports: 5025 queries a second for a static record and
  2113 for the miss that walks the whole precedence, on two shared
  vCPUs. `docs/dns.md` describes it without a plan in hand, including
  the limits and the one defect it shipped with.
- **Phase 7: Home IPAM v1.** A single binary, a systemd unit,
  packaging, and the first real deployment on the operator's own
  network. The milestone at which this becomes useful rather than
  interesting. Includes the simple web interface, built from
  vendored `sfui`, and the authenticating proxy in front of it;
  see `docs/api-design.md` for the identity model and the rule
  that keeps the interface from acquiring an API of its own.
  Per open question 3 as amended, this phase lands in the IPAM's
  own repository rather than here, and what lands here is whatever
  it needed from the libraries and could not get.

  **Split into 7a and 7b on 2026-11-30, because the survey found
  that this sketch is two phases in two repositories and that the
  second cannot start until the first lands.** The clause above
  about "whatever it needed from the libraries and could not get"
  was written as an afterthought and is most of the work: the
  survey read the operator's real configuration rather than
  guessing at it, and teneral cannot serve that LAN at all today.

  The correction that matters is that **the reference
  implementation on the operator's own network is not dnsmasq.**
  This plan's whole provenance discipline is built around dnsmasq
  because that is what Shaken Fist runs and what the lab can
  lawfully measure. The home LAN runs bind9 and isc-dhcp-server as
  host packages, with Pi-hole v6 in docker in front of bind, the
  two sharing port 53 on one host by listen address. dnsmasq
  remains the measured reference -- what to serve is read from the
  LAN's configuration, how to serve it is still cited to an RFC or
  measured against dnsmasq, and nothing is taken from either ISC
  package, both being MPL-2.0 in an Apache-2.0 tree.

  What the survey found missing is specific. The DHCPv4 front-end
  derives option 3 and option 6 from the arrival interface, which
  was right for Shaken Fist, where the gateway is the server, and
  is false on a LAN whose router, resolver and DHCP server are
  three different hosts; and five option codes the LAN sets have no
  encoder. The DNS front-end holds `a` records only, where the
  LAN's main zone carries eleven CNAMEs and six TXT records; it
  refuses an underscore in a record name, where `_acme-challenge`
  is both a record and a zone; it emits no apex NS, which is a
  divergence `docs/dns.md` calls tolerable only while nothing
  delegates; and it has no way at all to forward one name out of a
  zone it is authoritative for, which is what a certificate
  renewal needs. None of that reopens phase 6's schema: the zones
  migration's own comments anticipate a second record type and a
  file beside it, which is what 7a writes.

  **7a**, here, closes those gaps and proves them in the lab
  against a replica of the LAN's configuration. **7b**, in a new
  repository named `skep` -- chosen on 2026-11-30, open question 3
  having left the name unsettled -- is the product: the web
  interface, the proxy, the systemd unit, packaging, and the
  cutover of the real LAN, which waits for an interface that can
  show an operator the store's belief before they commit to it.
  One library gap is deliberately left to 7b rather than guessed
  at here: how an authenticated identity maps to a scope, which
  `docs/api-design.md` says wants deciding against a real
  authentik configuration rather than on paper. It is library work
  and lands here, as phase 9's lands in `shakenfist`.
- **Phase 8: Namespace datapath.** `setns` and one process over
  many networks, per 1c. The consolidation payoff, and the phase
  that tests whether phase 3's storage trait survives contact
  with a second backend.

  **Now planned, and its own file is the record. Two of this
  sketch's premises were wrong and are corrected here rather than
  left for a reader to trip over.** The second backend is not this
  phase's to build: open question 5 above asks it to *measure
  whether* Shaken Fist's scale needs one, no plan in this
  repository names a candidate, and building one with no consumer
  asking produces a second thing to maintain and no information a
  measurement would not give more cheaply. Phase 8 therefore
  measures footprint and throughput per namespace and writes the
  figure at which SQLite stops being the answer, as a gate phase 9
  can test a real Shaken Fist against; the trait gets its second
  implementation in phase 9 if it ever gets one. And the sketch
  describes the phase as `setns` and little else, where the survey
  found that the work is mostly elsewhere: three places in the tree
  state that moving a socket into a namespace is a change to
  `bind_udp` and `bind_tcp` "and to nothing else", and it is false.
  The address a DHCPv4 answer is derived from is read by
  `getifaddrs` in the *calling thread's* namespace, for every
  datagram, on a runtime worker -- so a namespaced datapath would
  hand a client another network's gateway and log nothing. That
  defect, not `setns`, is most of the phase.
- **Phase 9: Shaken Fist integration.** Teach Shaken Fist to
  configure teneral through the API instead of writing dnsmasq
  config files, or write the shim. Lands in the `shakenfist`
  repository and records its merge there. Should also record what
  Neutron would still need, which is mostly IPv6.
- **Phase 10: Generic content front-ends.** TFTP, then the HTTP
  metadata front-end that was the original motivation: publish a
  content blob against a client identity and serve it to that
  client on that interface. Note that the labs cannot test this
  half -- they boot no guest, so cloud-init datasource probing
  and PXE need a different rig, and this phase has to build one.

<!-- shared-block: plan-status-vocabulary v1 -->
Plan status vocabulary (shared block; do not edit -- the canonical
copy lives in shakenfist/development at
`templates/shared-blocks/plan-status-vocabulary.md`):

A status cell -- in the master plan's own Execution phase table, and
in the row `docs/plans/index.md` carries for the plan -- holds
exactly one of these terms and nothing else:

- `Proposed` -- written down as a concept, not yet scheduled.
- `Not started` -- scheduled, but no work has begun.
- `In progress` -- work has begun and has not finished.
- `Blocked` -- cannot proceed until something outside the plan
  changes. Say what, in the plan.
- `Complete` -- the work is done.
- `Abandoned` -- deliberately dropped without being done.
- `Superseded` -- replaced by another plan, which the plan names.

The term is the whole cell. No dates, no phase arithmetic, no
parenthetical qualifiers, no summary of what happened: a status is
read to decide whether a plan still wants attention, and prose in
that column has repeatedly grown until it could no longer be read
either by a person scanning the table or by tooling. Detail belongs
in the plan file, and a one-line summary belongs in the index's own
Intent column.

Matching is case-insensitive, so `In Progress` is accepted, but the
spelling above is the one to write.
<!-- shared-block-end -->

**In this repository.** The same term is written twice: once in
the master plan's own phase table, and once in the row the plan
carries in `docs/plans/index.md`. The index row is the whole-plan
status, so it only reaches `Complete` once every phase has been
completed, abandoned or superseded. `Proposed` is the right term
for a phase that is written down but deliberately not scheduled,
and this project has several: do not promote one to `Not started`
to make the table look busier.

<!-- shared-block: plan-push-audit-phase v6 -->
Push audit phase (shared block; do not edit -- the canonical
copy lives in shakenfist/development at
`templates/shared-blocks/plan-push-audit-phase.md`):

- Every master plan ends with a phase that runs the repository's
  `PUSH-AUDIT.md` over the whole plan's work. It is the last row of
  the Execution table and it is not optional. The rule binds every
  plan that carries the phase, which is decidable from the plan file
  alone: a plan that is already `Complete`, `Abandoned` or
  `Superseded` and does not carry the phase is not reopened to
  acquire one, and a plan that has the phase runs it even if it
  reaches `Complete` before the phase does.
- That phase audits what every phase of the plan landed, taken
  together, not the last phase alone. Read it from the recorded
  landings, either in one pass per landing with the findings pooled,
  or as the union of the landings' diffs. Never read it as one span
  from the first landing to the last, which also holds unrelated
  work. Auditing one phase at a time without pooling would miss what
  the phases did to each other -- the duplicated helper that only
  exists once phases three and six have both landed, the doc page
  that phase two made wrong and phase five never revisited.
- Once the plan's phases have merged, a diff against the default
  branch is empty and would read as a clean audit. The range is not
  reliably derivable after the fact either: unrelated work lands on
  the default branch between phases, so anything anchored on "since
  the plan file appeared" is far too wide. It has to be recorded. As
  each phase lands, what put it on the default branch goes into the
  plan: the merge commit of its pull request, whose diff against its
  first parent is the whole of what landed, or -- where the phase
  landed directly -- every commit of the phase, or its `first..last`
  range. A single commit is only ever enough when it is a merge
  commit. `first..last` is the label, not the range to diff: `A..B`
  excludes `A`, so a direct landing is read as `<first>^..<last>`.
  Drop the caret and the first commit of the phase falls out of the
  diff silently, which is where a version bump or a column addition
  tends to live.
- Where the Execution phases are a table, that record is a `Merged`
  column, added last so that a row which omits it still reaches
  `Status`; where they are prose sections it is a `Merged:` line in
  the phase's own section. The `Status` column keeps its single
  vocabulary term and nothing else (see `plan-status-vocabulary`).
  A phase that landed in another repository records `<repo> <sha>
  (#pr)` and is audited against that repository's default branch, as
  part of the pull request that lands it; the plan's own push-audit
  phase cites that audit rather than re-running it.
- Phases that landed before the plan started recording them are
  reconstructed rather than left blank. Recover what you can from
  `gh pr list --state merged` and `git rev-list --first-parent`, and
  say in the plan that the range was reconstructed. Do not trust a
  path-filtered `git log` on its own: it lists the commits that
  touched a path without saying which arrived directly and which
  arrived inside a pull request, and recording a commit that came in
  under a merge audits one commit of that pull request rather than
  the pull request. A reconstructed record may be a summary table in
  the audit phase's own section rather than a column or a line in
  the Execution table, which keeps retrospective archaeology out of
  a table that tracks live status. Where a phase accreted over
  months of unrelated commits and no range is recoverable, say that
  instead and name the paths the audit read -- an audit that says
  what it could not scope is a result; one that silently audits
  nothing is not.
- Findings land as their own pull request against the default
  branch, and the plan is not complete until they are resolved or
  explicitly declined in writing. A finding that is declined says
  why, in the plan, where the next reader will find it.
- Where the audit finds nothing, record that in the plan in one
  sentence. It is a real result, and a run of them is the evidence
  for making the phase conditional rather than mandatory.
- A repository with no `PUSH-AUDIT.md` still carries the phase, and
  the phase says that the runbook does not exist yet and what was
  done instead. Silently omitting it is what let the audit go
  untriggered for as long as it did. What is done instead is at
  least the checklist below, applied to the recorded ranges: it is
  a floor, not a substitute for a runbook, and a plan adds the
  questions its own repository's blast radius raises. Each item
  gets a verdict, or a sentence saying why it does not apply.
  Do not borrow another repository's runbook instead: a runbook is
  written for one repository's blast radius.
  1. Every recorded landing takes one of the forms above: a merge
     commit with two parents, whose diff is read against its first
     parent; every commit of a direct landing, or its `first..last`
     range read as `<first>^..<last>`; a landing in another
     repository, whose own audit is cited; or a statement that no
     range is recoverable, naming the paths the audit read.
  2. Anything the diff added that runs unattended -- cron, a timer,
     a scheduled workflow, a self-update -- reports its own failure
     somewhere a human sees, or is named as not doing so.
  3. No secret or token entered any repository, and no private
     hostname or IP address entered a repository more public than
     the one it came from.
  4. Anything the diff removed or renamed has no consumer left,
     checked by grep across every repository that could consume it
     rather than by assumption, with the greps stated.
  5. Where the repository publishes something -- an image, a
     release, a package -- a broken change fails closed: one that
     publishes nothing is recoverable, one that publishes something
     wrong is not.
<!-- shared-block-end -->

**In this repository.** `PUSH-AUDIT.md` exists at the repository
root and is referenced from `AGENTS.md`, so the final phase runs
it rather than explaining its absence. Note that every diff
command in it is written against `origin/develop...HEAD` via
`AUDIT_RANGE`: a stale local `develop` silently widens the audit to
unrelated history, so `git fetch origin` before starting.

`shakenfist/teneral` has existed on GitHub since 2026-11-27 and
`origin` resolves, so a phase lands as a pull request and its `Merged`
cell records the merge commit with the number, as phase 5's does.
Every phase that has already landed sets `AUDIT_RANGE` explicitly,
whatever form its cell takes: the merge-commit phases are not
exempt, and an unset variable diffs the working tree, so no commit
of this repository's own goes unaudited. Phase 1's teneral commits
and phases 2 to 4 predate the repository on GitHub and landed as
`first..last` ranges on `develop`; those cells stay as they are,
and each is audited with the caret, per `plan-push-audit-phase` --
`fa77a8e^..1337e79`, `482edf7^..8fa1b4b`, `a6189fc^..190425f` and
`14dce3a^..5a2ef38`. Phases 5 and 6 landed as one merge commit
each, so they are audited as `c2cfacc^1..c2cfacc` and
`2ad0f29^1..2ad0f29`. The six are read one at a time with the findings pooled
across all of them, or as the union of their diffs, per `plan-push-audit-phase`,
and never as one span from `fa77a8e` to `2ad0f29`, which also holds unrelated
work. Those six ranges are the whole of what this
plan has landed in teneral so far; the homelab halves of phases
1, 6, 7a and 8 (`homelab-deployments-lfs 658caab (!12)`,
`3b94326 (!13)` and `55ac9f6 (!14)`) are deliberately not among
them, for the reason the next paragraph gives. `!14` is one merge
request carrying two phases' experiments -- 9 and 10 are 7a's,
which merged in teneral without them, and 11 to 13 are phase 8's
-- so the same commit is the record for both rows.

One wrinkle is specific to this project. Some phases land in
**other** repositories -- the research spikes add a playbook to
`homelab-deployments-lfs`, and the Shaken Fist integration
changes `shakenfist`. The shared block above covers it: such a
phase records `<repo> <sha> (#pr)` and is audited against that
repository's own default branch, as part of the pull request that
lands it, and this plan's push-audit phase cites that audit
rather than re-running it. `homelab-deployments-lfs` is on the
private GitLab rather than GitHub, with `main` as its default
branch, so for it that record reads `homelab-deployments-lfs
<sha> (!NN)` and names a merge request. A phase that landed
elsewhere and recorded nothing is the failure mode to watch for
here, because this repository's own diff will look clean.

<!-- shared-block: plan-phase-landing v2 -->
Phase landing (shared block; do not edit -- the canonical copy
lives in shakenfist/development at
`templates/shared-blocks/plan-phase-landing.md`):

A plan's status and a repository's review state both live in files
that every branch would otherwise rewrite. Left alone, that turns
each of them into a merge-conflict hot spot, and it spends a pull
request and a full CI run on a change that is entirely prose.
Three rules keep them out of the way.

- **A phase is closed out in the first commit of the next phase,
  not in a pull request of its own.** By the time the next phase
  branches, the previous one has merged, so its merge commit is
  known and its `Merged` cell can record the thing the push-audit
  phase actually needs. This is the only ordering that works: a
  phase cannot record its own merge commit, and a separate
  close-out pull request buys that record at the price of a round
  trip. The close-out sets the finished phase's `Status` and
  `Merged` cells and the plan's row in `docs/plans/index.md`, and
  it is committed before the next phase's own work, so that the
  branch never claims the plan is further along than the default
  branch is.

- **The last phase closes itself out.** The push-audit phase is
  the last row of every plan, so no next phase will carry its
  close-out. Where the audit raises findings, the plan is not
  complete until they are resolved or declined. The test for who
  carries the cell is whether a pull request lands *after* the
  audit phase's own: that one is the carrier, and it can record
  the audit phase's merge commit, which by then is known.

  Two orderings leave no carrier, and neither is worth a
  follow-up pull request opened for the sake of one cell. Where
  the audit finds nothing, nothing follows the audit phase. Where
  the audit raised findings but their pull requests landed while
  the audit phase was still in review, nothing follows it either
  -- and that is the common ordering rather than the exception,
  because an audit phase that runs more than one review round is
  most of them, and a finding is usually fixed as soon as it is
  found. In both the phase sets its own `Status`, and the plan's
  index row, to `Complete` in its own pull request and records no
  `Merged` cell; where the findings landed first it names their
  pull requests in the row instead, so what the audit produced is
  still reachable from the table. The push-audit row is the only
  row permitted to omit the cell. The column exists so that the
  push-audit phase can reconstruct what to audit; the audit phase
  is last, so nothing ever reads its own row.

- **`REVIEWS.md` is not pruned or regenerated in a pull request
  that changes code or documentation.** Editing a reviewed file
  stales its mark, and adding or removing an in-scope file moves
  the header count, but neither is the landing pull request's
  business. `prune` regenerates the file whether or not it dropped
  anything, so the `prune-reviews` workflow heals both on the next
  push to the default branch. Pruning from a branch is also wrong
  more often than it is right, though not for the reason it first
  appears: `prune` compares each stamp against `HEAD`, which on a
  branch is the branch tip, so it drops the marks for the files the
  pull request itself touched while keeping marks the default
  branch has already pruned. Committing that state merges a review
  file computed from a stale tree, and can resurrect marks
  `prune-reviews` has already removed. Accumulated staleness is
  reported by the `review-coverage` audit, which recomputes
  coverage against `HEAD` and raises an issue once the backlog is
  worth a review session.

  **A review session is the exception**, and it is not optional
  tidiness: `stamp` regenerates `REVIEWS.md` as well as writing the
  marks, and the rows, the sidecars and the marks are committed
  together (see `docs/code-review-tracking.md`). Where a repository
  requires a pull request to reach its default branch, that is how
  a review session lands, so "not in a pull request" is about the
  kind of change, not the mechanism.

These rules assume phases land one after another. Where two phase
branches are open at once, each closes out only the phase it
directly follows.
<!-- shared-block-end -->

**In this repository.** The plan index is `docs/plans/index.md`.
Review tracking is set up: `REVIEWS.md` is generated and
`prune-reviews.yml` has run and pushed, so the `REVIEWS.md` rule above
applies.

## Agent guidance

### Execution model

<!-- shared-block: subagent-execution-model v1 -->
Sub-agent execution model (shared block; do not edit -- the
canonical copy lives in shakenfist/development at
`templates/shared-blocks/subagent-execution-model.md`):

All implementation work is done by sub-agents, never in the
management session. The management session is reserved for
planning, review, and decision-making. This keeps the management
context lean and avoids drowning it in implementation diffs.

The workflow is:

1. **Plan** at high effort in the management session.
2. **Spawn a sub-agent** for each implementation step with the
   brief from the plan, at the recommended effort level and model.
3. **Review** the sub-agent's output in the management session.
   Check the actual files -- the sub-agent's summary describes
   what it intended, not necessarily what it did.
4. **Fix or retry** if the output is wrong. Diagnose whether the
   brief was insufficient (improve it) or the model was too light
   (upgrade it), then re-run.
5. **Commit** once the management session is satisfied.

This applies to all steps, including high-effort ones. If a
sub-agent cannot succeed even with a detailed brief and the right
model, that is a signal the brief needs improving, not that the
management session should do the implementation itself.

Use `isolation: "worktree"` for sub-agents when the change is
risky or experimental; the worktree is discarded if the output is
unsatisfactory. For safe, well-understood changes, sub-agents can
work directly in the main tree.
<!-- shared-block-end -->

### Planning effort

<!-- shared-block: plan-planning-effort v1 -->
Planning effort (shared block; do not edit -- the canonical copy
lives in shakenfist/development at
`templates/shared-blocks/plan-planning-effort.md`):

The master plan itself is always created at **high effort** -- it
requires broad codebase understanding, cross-referencing several
source files, and judgment calls about scope and sequencing.

Each phase plan states the recommended effort level for planning
that phase. Phases that turn on design decisions, cross-component
coordination, protocol changes, or subtle correctness questions
should be planned at high effort. Phases that are mechanical, or
that follow a pattern already established elsewhere in the
codebase, can be planned at medium effort.
<!-- shared-block-end -->

**In this repository.** High effort is anything that touches the
binding store's schema or its lookup path, anything that parses
or emits bytes from the network, anything that decides which
network a request belongs to, and the API's shape. Those are the
places where a defect is silent, cross-network or both. Medium
effort covers adding a DHCP option that follows the shape of an
existing one, packaging, a documentation sweep, or adopting a
template from shakenfist/development with a worked example
already in the fleet.

### Step-level guidance

<!-- shared-block: subagent-step-guidance v2 -->
Sub-agent step guidance (shared block; do not edit -- the
canonical copy lives in shakenfist/development at
`templates/shared-blocks/subagent-step-guidance.md`):

Each phase plan includes a table like this:

| Step | Effort | Model | Isolation | Brief for sub-agent |
|------|--------|-------|-----------|---------------------|
| 1a | medium | sonnet | none | One-sentence summary of what to do and which files to touch |
| 1b | high | opus | worktree | Why this needs high effort: requires understanding X to do Y |

**Effort levels**, from cheapest to most thorough:

- **low** -- Purely mechanical changes: rename, reformat, add a
  log line, regenerate generated code. The brief is a complete
  instruction.
- **medium** -- The plan provides enough context to follow a clear
  brief. The sub-agent may read a few files, but the approach is
  already decided.
- **high** -- Requires reading several files, making judgment
  calls, or understanding non-obvious invariants. The sub-agent
  needs to think about edge cases.
- **xhigh** -- The setting for hard coding and agentic steps:
  long-horizon changes, or steps where the sub-agent must both
  research and implement.
- **max** -- Correctness matters more than cost. Expect
  diminishing returns and occasional overthinking; reserve it for
  steps where a wrong answer would be expensive to detect.

**Brief for sub-agent:** this is the key field. Write it as if
briefing a colleague who has never seen the codebase. Include what
to change, which files to touch, what patterns to follow, and any
non-obvious constraints.

A good brief front-loads the research the planner already did, so
the implementing agent does not repeat it. Instead of "add storage
functions for the new object", name the functions to add, the file
they belong in, the existing equivalent to mirror (with line
numbers), and any registration the change also needs.

A brief written to prevent a failure can reintroduce it. Before
writing a verification step, name each file it tests and say why
that file is quiet when the work did nothing. A file whose bytes
the run itself changes, because it carries a timestamp or the very
data the run bumps, can never report "nothing moved" as a whole
file, so it belongs in a did-anything-change test only if the
brief says which part of it is excluded.

The better the brief, the lower the effort level needed and the
lighter the model that can succeed.
<!-- shared-block-end -->

**In this repository.** A worked brief: instead of "add support
for DHCP option 121", write "add a `ClasslessStaticRoute` variant
to the option enum in `src/dhcp/options.rs`, encoding it per
RFC 3442 section 2 (destination descriptor: one prefix-length
byte, then only the significant octets of the destination, then
four octets of router), mirroring the existing
`SubnetMask` variant's `encode`/`decode` pair and its round-trip
property test in the same file, register it in the option
registry's match arm, and add a case to the differential rig in
`tests/differential/` asserting a real dnsmasq emits the same
bytes for the same configured route." A brief that names the RFC
section and the existing variant to mirror is the difference
between sonnet succeeding and opus being needed.

Two project-specific demands on every brief:

- **Name the provenance.** A brief that adds protocol behaviour
  says which RFC and section it comes from, or which
  observed-behaviour test in the differential rig pins it. "Match
  what dnsmasq does" is not an acceptable brief, because the only
  lawful way to find that out is to run it and record the result.
- **Name the network scope.** A brief that touches lookup or the
  binding store says whether the code it adds is per-network or
  global, because the two are indistinguishable in a single-network
  test and that is exactly how a cross-network bug ships.

### Model choice

<!-- shared-block: subagent-model-roster v1 -->
Sub-agent model roster (shared block; do not edit -- the canonical
copy lives in shakenfist/development at
`templates/shared-blocks/subagent-model-roster.md`):

The planner recommends which model is best suited to each step.
This is a judgment call, not a rigid rule -- the right model
depends on what the step requires, not on whether it is "planning"
or "implementation". The models available to sub-agents are:

- **fable** -- The most capable model available, for the hardest
  reasoning and the longest-horizon work: multi-step changes a
  single sub-agent must carry end to end, or steps whose
  correctness depends on holding a whole subsystem in mind at
  once. It costs materially more than opus, so reserve it for
  steps that have already defeated opus or are expected to.
- **opus** -- The default for steps needing deep reasoning,
  architectural understanding, subtle correctness judgment
  (locking, state machines, migrations), or intricate
  implementation that would be costly to debug if it were wrong.
- **sonnet** -- A good default for well-briefed implementation
  work. Faster and cheaper than opus, and effective when the plan
  front-loads the research and the brief leaves no broad judgment
  calls to make.
- **haiku** -- Suitable for purely mechanical tasks:
  search-and-replace, regenerating generated code, adding log
  lines, running commands. The brief must be a near-complete
  instruction.

Model choice interacts with effort level and brief quality. A
detailed brief compensates for a lighter model -- sonnet at medium
effort with a thorough brief often matches opus at medium effort
with a vague brief. The planner's job is to write briefs good
enough that the recommended model can succeed.

The model also determines the context window: fable, opus and
sonnet have 1M tokens, haiku has 200K. A step that must hold many
files in context at once may need one of the larger-context models
for that reason alone, even when the reasoning itself is
straightforward.

**When in doubt, skew to the more capable model.** Saving money
only matters if the outcome is still acceptable. A failed or
low-quality implementation wastes more time -- and therefore more
money -- than the heavier model would have cost. Recommend a
lighter model only when you are confident the brief is detailed
enough for it to succeed.
<!-- shared-block-end -->

**In this repository.** The project-specific checks referred to
above are:

- [ ] `pre-commit run --all-files` passes, and `ci.yml` runs the
      same command on every pull request.
- [ ] `cargo fmt --check`, `cargo clippy --all-targets --
      -D warnings` and `cargo test --all` are clean. Clippy
      warnings are errors here; a genuine exception carries an
      `#[allow]` with a comment saying why.
- [ ] `cargo deny check` passes. It is the licence gate as well as
      the advisory gate: a transitively GPL or AGPL dependency is
      a licence defect in an Apache-2.0 project, not a style
      preference.
- [ ] Where the change alters bytes on the wire, the differential
      rig was run against a real dnsmasq and the plan records the
      result. A protocol change with no differential case is
      incomplete.
- [ ] Where the change touches the binding store or lookup, there
      is a test with **two** networks holding the **same** address,
      asserting each gets its own answer. One network proves
      nothing about isolation.

### Management session review checklist

<!-- shared-block: plan-review-checklist v1 -->
Management session review checklist (shared block; do not edit --
the canonical copy lives in shakenfist/development at
`templates/shared-blocks/plan-review-checklist.md`):

After a sub-agent completes, the management session verifies:

- [ ] The files that were supposed to change actually changed --
      read them, do not trust the summary.
- [ ] No unrelated files were modified.
- [ ] The changes match the intent of the brief: not merely
      syntactically correct, but semantically right.
- [ ] The project's own pre-merge checks pass, including any
      generated code that has to be regenerated and committed
      (see the project-specific checks below).
- [ ] The commit message follows project conventions, including
      the `Co-Authored-By` line recording model, context window,
      and effort level.
<!-- shared-block-end -->

## Administration and logistics

### Success criteria

We will know when this plan has been successfully implemented
because the following statements will be true:

* `pre-commit run --all-files` passes, and CI runs the same
  command on every pull request.
* `make lint`, `make test` and `make deny` are all clean. Every
  `cargo` invocation goes through the `Makefile` into the build
  image; nothing Rust runs on the host.
* No dependency, direct or transitive, carries a GPL or AGPL
  licence, and `cargo deny` is what proves it rather than
  inspection.
* Every behaviour the daemon implements is traceable in
  `docs/provenance.md` to an RFC section or to a named
  observed-behaviour test. No entry says "as dnsmasq does" without
  one of the two.
* Every change to lookup or to the binding store carries a test
  with two networks holding the same address.
* Where the change alters bytes on the wire, the differential rig
  carries a case comparing those bytes with a dnsmasq exchange
  captured in the lab, and the case names the provenance rows it
  supports.
* Documentation in `docs/` describes any user-visible change.
  `AGENTS.md` changes only if a convention changed;
  `ARCHITECTURE.md` only if the shape of the system changed;
  `README.md` only if the pitch, the install story or the
  documentation links changed.

### Documentation index maintenance

When creating a new master plan from this template, add one row to
the table in `docs/plans/index.md`: the date the plan was written,
a link to it, a one-line intent, and its status from the
vocabulary above. Rows run oldest first. One row per master plan,
never one per phase -- the phases are tracked in the plan's own
Execution table, and duplicating them in the index is how the two
drift apart.

The index row carries the whole-plan status, so it only reaches
`Complete` once every phase has been completed, abandoned or
superseded. Update it as the plan progresses, not only at the end.

Once a plan has been finished for 90 days it is retired as
shakenfist/development's `docs/plan-retirement.md` describes: its
reasoning is moved into docs/ and its *Future work* is filed as
issues. Write both so they survive being read by someone who was
not here.

<!-- shared-block: plan-closeout-sections v1 -->
Plan close-out sections (shared block; do not edit -- the
canonical copy lives in shakenfist/development at
`templates/shared-blocks/plan-closeout-sections.md`):

### Future work

We should list obvious extensions, known issues, unrelated bugs we
encountered, and anything else we should one day do but have
chosen to defer to here, so that we do not forget them.

* **Done: dnsmasq's DNS side is measured.** Phase 6 redeployed
  `playbooks/linux-bridge-lab-debian-13.yml` on 2026-11-29 and took
  all ten measurements the entry asked for, before writing any of the
  front-end: `docs/provenance.md` now carries nineteen `dns-` rows, on
  dnsmasq 2.91-1+deb13u2 and kernel `6.12.118+deb13-amd64`, scoped to
  that deployment and separate from the two earlier ones. Twenty-nine
  captures were copied off the instance before it was torn down,
  beside their digests. What was measured includes everything the
  entry named -- which DNS files a SIGHUP re-reads and which it does
  not, what `domain-needed` and `bogus-priv` do to a query, and the
  shape of a reply for a name the server does not hold, which turns
  out to differ between a domain the reference merely serves locally
  and a zone it has been declared authoritative for. Taking them first
  was worth it: three of the phase's decisions met evidence that did
  not match them, and one row records a reverse-query leak in the
  default configuration that nobody had looked for. Nothing came back
  unmeasured. What the lab still cannot show is what it boots no guest
  for, which is PXE and the boot options.
* **Done: what a home LAN asks of the server is measured, and a replica
  of it was served.** Phase 7a took twenty-two measurements of dnsmasq on
  2026-11-30, before building anything, and five of its decisions met
  evidence that did not match them: the reference does not split a long
  option; its per-name forward does not work inside a declared zone at
  all, which is why the lab's stub upstream is the whole of the evidence
  for that feature here; its apex NS names a host it then answers
  NXDOMAIN for; its order for a configured option is its configuration
  reversed; and it accepts an underscore from a client where teneral
  refuses one, on RFC 1123. A second deployment then served a replica of
  the LAN -- seven option values, a zone with aliases and text records,
  a forwarded `_acme-challenge` name and sixty-five reservations, beside
  a second network configured differently throughout -- driven by the
  debugging client alone, and the stub's list of names it was asked came
  out exactly the three configured and none from the other network. The
  real cutover is 7b's: sixty-four reservations and 175 records entered
  by hand through a command line is a worse configuration system than a
  file in git, and the IPAM is what makes the database the better place.
  The first measurement on a slower processor also showed that DNS
  throughput figures do not travel: 3054 queries a second for a static
  record there against 5025 in phase 6's lab, with the ratios between
  shapes reproducing.
* **A network namespace holding more than one interface was
  never tested.** Phase 1c found `SO_BINDTODEVICE` and
  `IP_PKTINFO` unnecessary on the receive path, but only because
  each gateway namespace in the lab held exactly one interface.
  The case teneral will actually meet is a namespace with
  several, where the arrival interface has to come from
  `IP_PKTINFO` and the reply has to name its egress per message.
  Phase 8 should run that configuration before it trusts the
  per-socket answer.

  **Partly answered, on the send side and for DNS only.** The DNS
  front-end was run with two served interfaces in *one* namespace,
  both holding `10.0.0.1/24`, which is the configuration this entry is
  about. Two findings came out of it, both in
  `sock-same-address-port-needs-bindtodevice`: two sockets cannot hold
  one address and port unless each names its interface with
  `SO_BINDTODEVICE`, so the daemon would not start at all without it;
  and naming the interface is also what decides the egress, two
  equally specific routes covering the shared prefix. So the reply
  path is settled for a socket that names its device.

  **Answered on the receive side, and this entry is closed.**
  `IP_PKTINFO` for arrival and egress and per-interface
  `SO_BINDTODEVICE` are both in the datapath. Lab experiments 6 and
  10 served DHCPv4, and DNS, on two networks each holding
  `10.0.0.1/24` in one namespace, the second configured differently
  in every respect the software can configure so that every result
  is also an isolation result. Phase 8 ran the remaining cases --
  non-root namespaces, and one namespace holding two interfaces with
  another holding one -- as one process serving three networks, with
  DHCPv4 and DNS on all three, each answering with its own
  configuration and no client able to obtain another's. Which
  namespace each thread stood in was read from `/proc/<tid>/ns/net`:
  one per served namespace and none of the runtime's own outside the
  daemon's.
* **Done: the lab was redeployed, and the differential rig now
  compares.** Phase 5 redeployed
  `playbooks/linux-bridge-lab-debian-13.yml` in
  `homelab-deployments-lfs` on 2026-11-27, rather than inventing a
  rig of its own, and ran dnsmasq and then teneral on the same two
  overlapping bridges. The second deployment ran a later kernel and a
  later dnsmasq package than the first, so `docs/provenance.md`
  scopes the two separately and no row claims more than was measured.
  It produced twelve observed rows and thirteen cases, six captures
  retained outside the repository beside their digests, and one
  defect: teneral was emitting replies shorter than the BOOTP minimum
  that a conforming receiver is told to discard, which is now fixed
  and has an RFC-cited row beside the observed one. The rig gained a
  `[network]` table in a case, a subject that answers against it, and
  a comparison that is field-wise and reports every difference, and
  the one case that was `pending` is `compared`. What remains
  unmeasured is what the lab cannot show: it boots no guest, so PXE
  and the boot options wait for phase 10, and what the reference
  implementation does with a BOOTP-only client where one *is*
  configured was not measured.

  **The deployment did not survive, and the bet it rested on should
  not be made again.** Phase 5 left `lbrlab-1795723089` running on
  purpose, on the reasoning that a re-measurement is two commands
  while the lab is up and impossible once it is gone. Phase 6's
  survey looked for it on 2026-11-29 and found no instance on
  `sfcbr` whose name matches `lbr`, in any namespace, out of
  sixty-two. Something reaps them, and nothing here said so. A phase
  that wants a measurement deploys the lab for itself, records the
  deployment identifier with the kernel and dnsmasq versions its
  rows are scoped to, and tears it down when it is done.
* **The `dhcproto` defect is fixed upstream and the fix is not
  released.** `Message::chaddr()` panics on a DISCOVER whose
  `hlen` exceeds 16, and the zero-copy path over-reads into
  attacker-chosen bytes instead. The patch staged under
  `upstream/dhcproto/` was filed as
  bluecatengineering/dhcproto#111 on 2026-11-22, with minor
  edits, and **merged on 2026-11-24** as `6194561`; the drafted
  issue was not filed, because that project has not used its
  issue tracker since 2023. Phase 5 rejects
  `hlen > 16` at ingress, before any accessor is called, and the merge
  does not soften the need:
  0.15.0, published 2026-05-19, is still the only release and
  still carries the defect, so every version this project can
  resolve panics on that packet. What the merge does change is
  what to watch for -- the next release, rather than a review --
  and whether the guard can eventually be dropped is then a
  question about the floor in `Cargo.toml` rather than about
  upstream.
* **Renovate cannot see the Rust toolchain tag, so the base image
  will never be bumped automatically.** The tag lives once, in the
  `Makefile`, as `RUST_IMAGE` passed to a default-less `ARG` in
  the `Dockerfile` -- which is the single place it was meant to
  live, but Renovate's dockerfile manager reads `FROM` lines and
  cannot see a version arriving as a build argument. Fixing it
  means a `customManagers` rule in `renovate.json` matching the
  `Makefile` assignment, with `datasource: docker` and
  `depName: rust`. Until then the toolchain only moves when
  somebody edits that line by hand, and nothing says so.
* **Part of the GitHub side of the build and review arrangement is
  not set up.** The repository exists, and the lanes run: `ci.yml`,
  CodeQL, the secret scan, the supply-chain lane, the settings export,
  the reviewer and `prune-reviews.yml` have all run, and the last two
  have pushed. What is outstanding is the seven steps in *GitHub-side
  adoption* in the execution notes of [phase 2's plan
  file](PLAN-teneral-implementation-phase-02-foundations.md),
  as checked against GitHub on 2026-11-30: **done** is the
  `review-marks` environment, which exists but carries no
  deployment-branch policy, so step 2's own test -- one `develop`
  policy and nothing else -- is not met and a key added to it would be
  readable from any branch; **outstanding** are the ruleset on
  `develop` (no ruleset exists, and branch protection answers 404),
  the merge queue that ruleset makes work, the `release` environment
  with required reviewers, and the tag ruleset on `v*`. The App and
  key of step 3 are needed only once the ruleset requires a pull
  request, so they are not yet owed, and the push uses
  `GITHUB_TOKEN` in the meantime. The registration in the fleet's
  table (step 4) is cross-repository work and was not verified from
  here. No tag has been pushed, so `release.yml` has never run.
  None of the outstanding steps is ticked, worked around or disabled,
  and `docs/development.md` summarises them for a reader who never
  sees this plan.
* **Teneral is not registered in the fleet's own records.** Two
  changes to shakenfist/development that this phase could not make
  from here: a row for teneral in the "Projects using these
  templates" table in `templates/review-tracking/README.md`, with
  its default branch and the identity its prune job pushes as; and
  bringing teneral into scope for the weekly consistency audit,
  which is what would notice a drifted template copy here in
  future. Both are cross-repository work and so land in that
  repository, not this one.
* **ryll's CodeQL workflow is the drifted copy, not teneral's.**
  Establishing that teneral's bytes were right turned up that ryll
  carries the same workflow with floating `@v4` action tags where
  the fleet template pins by commit. Worth a one-line fix in ryll,
  and worth noticing that nothing reported it.
* **A release ships one unpackaged binary.** The release workflow
  builds `make release` and uploads the binary; there is no `.deb`,
  no `.rpm`, no tarball and no registry, because teneral has
  nothing worth installing yet and choosing a package format in a
  workflow is a decision made by the wrong person. Phase 7b is where
  packaging is actually decided, and it should revisit the release
  artefact at the same time.
* **The epoch does not cover a restore of the same database file;
  minting one is half done, and detecting the need for it was
  declined.** A cursor's epoch is what tells a returning consumer
  "carry on from here" apart from "that number belongs to another
  store's history", and it is generated once, by the engine, when
  the database is created. So it lives in the file -- and a
  file-level restore from a backup brings it back unchanged,
  together with a sequence counter wound back to whenever the backup
  was taken. A consumer whose position is *ahead* of the restore
  point is caught, as a position the store never issued. A consumer
  whose position is at or below it is caught by nothing at all: its
  cursor is one the restored store has issued, so it resumes, and is
  then served different events under numbers it has already seen.
  That is the project's signature failure mode with a known and
  ordinary trigger. **Done:** `mint_epoch` exists and is reachable,
  as an operator's operation over the control socket
  (`teneral mint-epoch`), needing the `admin` capability or the
  owning peer; it returns the first cursor of the new order and the
  sequence counter does not restart. The restore procedure -- mint
  before any consumer reconnects -- is in `docs/control-api.md`.
  **Considered and declined:** having the daemon notice that it has
  been handed a restored file, and refuse to serve it until an epoch
  has been minted. Every detector needs durable state outside the
  database, such as a remembered high-water mark, and the restore
  that rewinds the database is a restore of the data directory that
  remembered it, so the detector comes back rewound too. It would
  fail exactly when it is needed and be trusted anyway, which is
  worse than having none. What stands in for it: the daemon logs the
  epoch, who minted it and when, the schema version and the latest
  position at startup, the diagnostics report the same, and
  `NEVER_ISSUED` is a distinct answer that says a store has gone
  backwards. Revisit only if a detector can be found whose state
  survives the restore it is meant to detect.
* **The sweep interval is chosen, and it is still the stickiness
  knob.** RFC 2131 section 4.3.1's second selection step gives a
  client back the address it held under a lapsed lease, and the store
  knows which address that was only because the lapsed lease row is
  still there. The sweep deletes that row, so the interval is both
  how soon a consumer is told an address was given up and how long a
  client keeps getting its old address back. Phase 5 chose a day
  (`--sweep-interval`, 86400, no sweep at startup) and **optimised
  for the stickiness**: the expiry event is a convenience, since
  every read evaluates expiry against the clock, while the lapsed row
  is the only source of address stability teneral has, it choosing the
  lowest free address where dnsmasq chooses by client identity.
  What this did not fix is that the two remain one knob. Decoupling
  them means a **grace period**: the sweeper emits the expiry when
  the lease lapses and deletes the row only after the grace period
  has also passed, which is two writes and a row state the schema
  does not have. Do that when a consumer needs expiry events promptly
  and still wants a returning client to get its address back; until
  then a reader meeting an address-stability complaint should find
  this design rather than the symptom. It is documented in
  `docs/dhcpv4.md`, `docs/control-api.md` and `docs/binding-store.md`.
* **Declined: a client that stops presenting its client identifier
  is still not recognised as its lease's holder.** A lease records
  one holder, the highest-precedence attribute the client presented
  when it acquired the address, so a client that supplied a client
  identifier and later stops supplying one looks like a different
  client: it is given a second address while the first stays held
  until it lapses. Phase 5 decided not to mitigate it. The obvious
  mitigation, consulting every attribute a client presents rather
  than only the recorded one, is already what the lookup does, and
  it is not the problem; what cannot be fixed that way is the lease
  recording one holder. Doing better means recording every attribute
  a client presented at acquisition and matching on any of them,
  which is a side table, a retention question and a deliberate
  decision to treat two identities as one machine -- the guess RFC
  2131's warning about hardware addresses is about -- and a store
  that guessed would hand one client another's address wherever the
  guess was wrong. The behaviour, its cause and its consequence are
  now in `docs/dhcpv4.md` and `docs/binding-store.md`. Revisit only
  with a consumer that can say two identities are one machine. Phase
  7a's lab met it from outside: a reservation keyed on a hardware
  address does not cover a client presenting an identifier and one
  presenting none at the same time while a lease is live, the second
  being refused with the holder named until `revoke-lease` freed the
  address, which is the identity model behaving as designed.
* **There is no `update_binding_revoking_lease`.** The store offers
  "configure this binding, taking the lease on the address away
  from its holder in the same operation" and has no matching form
  for changing a binding that already exists. The specification
  names only the create form, so only that was built, and the gap
  was documented rather than hidden. Whether it is needed is a
  question for a consumer: changing an existing binding's address
  onto an address something else is holding is the case it would
  serve. Phase 4 looked, and nothing in the API's shape needs it:
  changing a binding on to an address something holds is refused
  with the holder named, which is a legitimate answer, and a
  consumer that wants the address can revoke the lease and retry.
  Fill it when a consumer needs it, as one transaction like its sibling rather than as a revoke
  followed by an update, because the two-step form has a state in
  which the address was taken from a client and the binding that
  justified taking it was never written.
* **Done: the number of live read handles is bounded.** Each live
  view holds a read transaction on a thread of its own, which is what
  makes a consistent view across a caller's awaits possible and is
  why the number alive at once wants bounding. Phase 4 set the bound
  at 64, configurable as `--max-live-views`, and the refusal lives in
  the control plane: one function in `teneral-api` is the only place
  a view is opened, and it takes a permit first, refusing a request
  with `TOO_MANY_VIEWS` and a retry hint when none is free. The
  watch's own reader waits for a permit rather than being refused,
  since a reader that gave up would leave every consumer silently
  behind. The store's own `live_views()` is on the trait now, and
  the diagnostics report it beside the bound, because the bound is
  enforced on the views this daemon opened and the count is every
  view in the process -- the arrangement that notices the day they
  disagree, which phase 5 makes matter by putting a datapath in this
  process. The permits are `pub(crate)`, so the datapath cannot take
  one and does not: it bounds itself by answering one packet at a
  time per socket, so the views it can hold at once is the number of
  interfaces an operator configured rather than a number a client can
  drive. Phase 8 then multiplies that by the namespaces it serves.

  **Reopened in part, by measurement: the DNS front-end has no such
  self-bound.** That paragraph is true of DHCPv4 and false of DNS.
  Every DNS query calls `store.read()`, each view is a thread, and
  the library spawns a task per request, so the number of views live
  at once is driven by clients rather than by an operator. The lab
  counted **81 live views against the 64 the diagnostics report as
  the bound**, with nothing refused, because that bound belongs to
  the control plane and the datapath cannot take its permits -- the
  arrangement that was always meant to make a disagreement visible,
  reporting the disagreement it was built for. It is a cost rather
  than a defect at present: a view is created and joined per query,
  and 11 MB served three networks. What would make it one is a
  deployment where the query rate times the view lifetime exceeds
  what the host will give threads, and the lever is either a bound
  the datapath can take or the per-network cache the DNS phase
  declined. Recorded where both numbers are reported, in
  `docs/binding-store.md`.
* **Content blobs have no capability yet.** Reading one is its own
  capability, because a blob holds credentials, and it arrives with
  the blobs in phase 10. Capabilities are rows of text rather than a
  schema, so adding it is an insert and not a migration.
* **How an authenticated identity maps to a scope is undecided, and 7b
  cannot decide it from another repository.** Phase 4 built tokens, their
  scopes and who may mint one: a scope is a set of network names and a
  set of capabilities, held as rows, enforced in the store and in one
  exhaustive `match` in `teneral-api`. What does not exist is the step
  before it. The home IPAM's binary sits behind an authenticating
  reverse proxy that forwards the authenticated user as request
  headers, and those headers are evidence only because the proxy is the
  only thing that can reach that listener. Something has to turn
  "this user, in these groups" into the networks that person may touch
  and the capabilities they hold, and `ARCHITECTURE.md`'s rule is that
  it is teneral that does it, because teneral is the only component
  that knows what a network is. 7b needs three things from these
  libraries, each of which lands here: a way to state the mapping that
  the daemon keeps as store state and not in a file, this project
  having no configuration file; a function that takes an identity as
  the proxy presents it and returns a scope the existing token model
  can enforce, so that the IPAM binary links a library and never reads
  the store; and a decision about what an identity with no mapping
  gets, which has to be nothing and has to be stated, since the
  silent-wrong-answer failure here is a stranger who can see a network.
  `docs/api-design.md` says the design wants a real authentik
  configuration in front of it rather than a paper one, which is why
  7a declined it and why 7b's planning starts here. `plan-blockers`
  carries it as a note on the phase 7a plan.
* **The daemon has no logging framework.** It writes one line per
  message to standard error, for a unit file to capture into the
  journal, which supplies the timestamps and the filtering. Whether
  to carry a framework is a packaging decision and belongs with the
  rest of the deployment, so the packaging phase should make it.

* **The recursion-available bit is clear on an authoritative answer,
  and that is wrong.** RFC 1035 section 4.1.1 defines `ra` as denoting
  whether recursive query support is available *in the name server*,
  which is a property of the server rather than of the answer being
  returned. Teneral sets it only on an answer its forwarder produced,
  so a network that has upstream resolvers configured -- one that
  really will recurse -- still clears the bit on every answer out of
  its own zone. The reference implementation sets it on everything, as
  the differential corpus records. A stub resolver that believes the
  bit could stop asking teneral for any name outside the zone, which
  is the interop risk. The bit is not teneral's to set today: hickory
  builds the response header inside its own request handling from
  which handler answered, and a zone handler returns a lookup result
  and never sees the header -- the same obstacle that keeps an
  Extended DNS Error off a refusal. Fixing either means wrapping the
  server's response handler, which is one piece of work that would
  close both. The corpus keeps `ra` in its divergent list so that the
  day it becomes settable, the case fails and says so.
* **Done: a DNS socket that dies stops the daemon, where a DHCP one
  does, and it is noticed at the next read of the socket rather than
  when it dies.** Phase 7a made each served interface two servers, one
  per socket, because the library's wait ends only when every socket a
  server owns has ended, and a server that ends unasked stops the daemon
  with a message naming the transport, the interface and the network.
  The lab destroyed both UDP sockets of a running daemon with `ss -K`
  and measured the bound: the daemon was still running sixty seconds
  later with nothing asked of it, and stopped one second after the next
  query. A socket destroyed from outside keeps its address and loses
  its interface binding, and nothing reports it until something reads.
  Closing the gap would mean polling a socket nobody is using, a cost on
  every served interface for a failure nothing yet notices, so it was
  left; revisit it if an idle network ever matters, and until then read
  the log's time as the next query's and not the failure's. A household
  asks constantly.
* **A refusal carries no Extended DNS Error, so it is not
  diagnosable.** A network with no upstream resolver answers REFUSED
  for a name outside its zones, which is what the reference
  implementation was measured doing -- but the reference also carries
  an EDNS Extended DNS Error of 14, "Not Ready", which tells the
  client *why* it was refused rather than only that it was. Teneral
  sends the bare REFUSED. Two things stop it: `hickory-proto` 0.26.4's
  `EdnsCode` has no extended-error variant, so the option could only
  go out as `Unknown(15)` with hand-built bytes; and the response's
  EDNS is assembled inside hickory's own request handling, which
  inserts NSID and nothing else and is not reachable from a zone
  handler. Emitting one means wrapping the server's response handler
  and rebuilding each message. Worth doing when something is actually
  being debugged through it, or if a later hickory exposes the
  option.
* **A zone's serial can go backwards, and nothing notices because
  nothing reads it.** It is derived rather than stored: the greatest
  cursor sequence among the zone row and the static records inside
  it. Deleting the newest record therefore lowers it. Nothing
  compares serials here -- zone transfer is refused, there is no
  secondary and no NOTIFY -- so the defect is latent rather than
  live, and it belongs to whichever phase adds a secondary. Two
  fixes would close it, each with a cost: a serial column, which is
  a migration and the bookkeeping the derivation exists to avoid;
  or the store's own global cursor, which is monotonic but advances
  on every write anywhere, so a secondary would re-transfer every
  zone whenever an unrelated lease moved. Deciding between them
  wants the consumer that cares.
* **The DNS front-end's per-network footprint has not been measured,
  and it is the largest per-network cost in the daemon.** A served
  interface holds a catalog, and a catalog holds one zone handler per
  zone, one reverse handler, one forwarder with a resolver and its
  cache inside it, and -- the number worth noticing -- eighty-three
  handlers for the private, shared and link-local reverse spaces,
  because a reverse zone can only be cut at an octet and `172.16/12`
  and `100.64/10` are sixteen and sixty-four zones respectively. For a
  home deployment serving one network that is nothing. For the
  hypervisor case, which is hundreds of networks in one process, it is
  hundreds of resolver caches and some tens of thousands of catalog
  entries, none of it measured and all of it built at startup. The
  namespace phase is where it should be measured, since it is the
  phase that multiplies it; the obvious lever if it hurts is sharing
  one immutable set of private reverse handlers across catalogs, which
  is safe precisely because those handlers read nothing and answer the
  same denial for every network. The forwarders may not be shared, for
  the reason `docs/dns.md` gives.

  **Measured, and the expectation was the wrong way round.** Phase 8
  took resident memory for a daemon serving one namespace, two and
  three, each with a network of its own: a namespace costs about
  179 kB and one thread, and a *network* costs less than a
  resident-memory reading resolves at all. So the per-network cost
  this entry is about has a bound rather than a figure, and the bound
  is low enough that three networks across three namespaces is an
  11 MB process -- the opposite of the expectation that the
  per-network cost would dominate the per-namespace one. What the
  measurement does not reach is the hundreds-of-networks case this
  entry was written for, because three is not hundreds: the
  eighty-three private reverse handlers are still built per network,
  and sharing them is still the lever if the figure ever matters.
  Phase 9, against a real Shaken Fist, is where it would show.
* **A DNS query costs a store read, and the figure says no cache is
  needed yet.** Measured in the lab on two vCPUs shared with the
  daemon, so every number is a floor: 5025 queries a second for a
  static record, 4018 for a binding's name, 3334 for a PTR, 2113 for a
  miss inside a zone -- which walks the whole name precedence and then
  builds an SOA -- and 181943 for an answer out of the forwarder's own
  cache. The honest reading is that the question is closed for the
  deployments this project has: five thousand a second is ample for a
  home or a hypervisor network, and the design that keeps the answer
  fresh is worth more than the throughput. What the thirty-six-fold
  gap says is that the store read *is* the cost, so if anything ever
  serves tens of thousands of queries a second the lever is the
  per-network cache the DNS phase declined -- invalidated by the cursor
  the watch primitive already delivers -- and the in-zone-miss figure
  is the one to watch, being both the cheapest query to send and the
  most expensive to answer.
* **Nothing tells a consumer that a client's name has changed hands,
  and a renewal that omits option 12 takes a name away.** The
  collision rules themselves are settled and tested: the precedence
  lives on the read path, so a binding configured after a lease took
  the same name takes it back with nothing swept, and a lease that
  lapses releases its name to whoever is next in line at the following
  query. Two questions behind them are not. A projected record has no
  event of its own, so a consumer watching bindings and leases sees
  the row change but is never told that `laptop.lan` now answers with
  a different address -- which is correct by construction and still
  means a user interface wanting to show "this name moved" has to
  compute it. And a renewal carrying no option 12 clears the name, so
  a client whose implementation sends the option on a first grant and
  omits it on renewal silently leaves DNS mid-lease. That was accepted
  deliberately, because clearing the name produces a resolution
  failure somebody notices while keeping a stale name produces an
  answer that is quietly wrong, and both measured clients send the
  option on renewal. Revisit if a client is found that does not.
* **`ring` is in `Cargo.lock` and in no build, and a future
  advisory against it could still fail CI.** `hickory-proto`'s
  `std` feature carries the weak reference `"ring?/std"`, which
  enables ring's own `std` feature only if something else has
  already enabled ring; nothing has, because `dnssec-ring` is off.
  Cargo records a lockfile entry for the referenced optional
  dependency anyway, so `ring` and `untrusted` sit in the lockfile
  while `cargo tree -e normal` and every build's compile lines show
  neither. `cargo deny check advisories` reads the lockfile rather
  than the build graph, so a RUSTSEC advisory against `ring` would
  fail the supply-chain lane over a crate this project never
  compiles. The fix, when that day comes, is an advisory ignore
  naming the crate and this reason -- not an `exceptions` entry,
  which is about licences.
* **Done in part: a static record may now be an address, an alias or a
  text record, and the types still missing are SRV, MX, AAAA and NS.**
  Phase 7a rebuilt `static_record` to widen the CHECK -- SQLite cannot
  alter one -- and added the types together with the answers that serve
  them, which is the rule: a type nothing answers would be a configured
  answer that is silently never given. An underscore is allowed in a
  record name and not in a host name or a zone suffix. What is missing
  is specific. **SRV** is the first consumer's to ask for, its name
  being the reason an underscore was needed, and it wants a record whose
  data is four fields rather than one. **MX** likewise, and nothing in
  the household has asked. **AAAA** is missing for a different reason:
  IPv6 is out of this project, and a name held with an address record
  and asked for AAAA is correctly NODATA. **NS** at anywhere but the
  apex is a delegation, which nothing here does, and the apex NS is
  derived and cannot be overridden. A type is added in three places in
  one commit -- the store's constraint, its record type and the
  front-end's answer -- and the first consumer to ask is what drives
  it.
* **An upstream resolver has no port and no preference.** It is
  keyed `(network, address)`, so a network cannot forward to two
  resolvers at one address on different ports, and cannot say which
  of its resolvers to prefer. Port 53 is what a home deployment
  uses and no consumer has asked for another, which is the discipline
  the option table was built under. A forwarded name has no port for the
  same reason. It does
  have one cost today rather than later: a test with a stub
  upstream must bind a distinct loopback address on port 53 rather
  than an ephemeral port, which works because `127.0.0.0/8` is all
  local and the build container's unprivileged ports start at zero.
  Adding a port means the key grows a column.
* **Done in part: a network's DHCPv4 options are a table, and seven
  codes are configurable.** Phase 7a added `dhcp_option`, keyed
  `(network, code)`, with codes 3, 4, 6, 42, 44, 119 and 121; a value
  for 3 or 6 replaces the derived one and no row leaves it alone. What
  is not done is deliberate. **Options 249 and 150 were excluded**:
  both are defined and neither is set in the LAN's configuration, 249
  being the Microsoft spelling of option 121 and 150 a TFTP server
  address. A code nothing serves would be a configured answer that is
  silently never given, and the column's constraint lists exactly the
  codes there is an encoder for, so the next code arrives in one change
  with its encoder. **Options 1, 28, 51, 53, 54, 58 and 59 are not
  configurable and will not be**: a mask, a broadcast address, the lease
  timers and the server identifier are facts about the interface and
  the lease. The scope is a network and not a binding, so a value
  cannot be overridden for one client, and nothing has asked; the
  shape is the same row with a scope column. An MTU and the boot options
  wait for phase 10. The order of the five codes with no derived value
  is teneral's own choice -- ascending, after option 15 -- because the
  reference's order is its configuration reversed and is not a protocol
  fact; see `docs/dhcpv4.md`.
* **Declined: RFC 3396 splitting of an option above 255 octets.** An
  option whose value exceeds 255 octets is refused on the write path,
  naming its length, and never split across several instances of its
  code. The reason is that `Answer::encode` is infallible, which is why
  there is no error path through the function that builds the bytes a
  hostile client reads. Splitting would put a second encoding and a
  length computation inside it; refusing keeps the fallible part where
  an operator is standing. The reference implementation was measured
  refusing the same configuration at the same limit and declining to
  start, and never splitting, so this is a match; the premise the plan
  was first written on, that it splits, was false. What it costs is
  that a search list or a route table that does not fit in one option
  cannot be configured: the household's are 20 octets after compression
  and 5, against 255. The length checked is the uncompressed one, an
  upper bound on what any conforming encoder writes. Revisit only with
  a configuration that does not fit, and then split at the write path's
  boundary and not in `encode`.
* **The total size of a reply carrying several configured options is
  unbounded, and this is a defect and not a divergence.** The store
  refuses a value above 255 octets, one code at a time, and `encode`
  sends an answer whole. Seven codes at that bound, with a suffix and a
  client's name, make a DHCP message of 2,386 octets where RFC 2131
  section 2 obliges a client to be prepared for 548 of them -- 576 of
  IP datagram -- and on the link this deployment uses that is two IP
  fragments. Three findings bound what can be said. RFC 2131 does not
  oblige a server to honour the client's stated maximum: section 3.5
  says a client SHOULD send option 57 and the only server-side rule is
  that a reply MUST NOT carry one. RFC 2132 section 9.10 sets that
  option's minimum legal value at 576, so a client sending it is asking
  for more and not for less. And **teneral does not read option 57 at
  all**, so it has nothing to budget against. The reference accepts a
  value too large for the reply, drops it and logs `no space left in
  packet` (`dhcp-option-without-room-is-dropped-silently`), and **which
  option it drops was not measured**, so there is no drop policy to
  copy. A bound on the write path cannot be made honestly because the
  store does not know the suffix a network publishes, the client's own
  name or what the client can accept. So a fix needs three things: the
  parser reading option 57, with the measurement that is its own;
  a budget computed per reply, from what the client said, against the
  per-answer length the encoder already computes; and a decision, with
  something to measure it against, about which option is dropped first.
  Until then the household's configuration is 59 octets of options in a
  reply of 412 against the 548 a client must accept, a test asserts
  both, and a test asserts that the worst case exceeds the bound, so
  that bounding it without saying so fails. Nothing here comes near the
  limit; the exposure is an operator who configures several long values.
* **A DECLINE is revoked and logged, and the address may be offered
  again.** A DECLINE says the address teneral handed out is already
  in use by something the store does not know about. Phase 5 revokes
  the lease and logs the event, so the address returns to the pool
  and the next client may be offered it; if the conflict is
  permanent the same address is offered, declined and revoked in a
  loop. Stopping that needs an exclusion: a state the store does not
  hold, consulted by allocation, that expires on its own. That is a
  store change with a retention policy of its own -- how long an
  excluded address stays excluded, whether an operator can clear it,
  whether it is an event a consumer watches -- and an API surface to
  list and clear exclusions. Build it with a consumer that can say
  how long a conflicting address should stay out of the pool. What
  was not acceptable, and is not done, is dropping a DECLINE
  silently: it is the clearest evidence a server gets that its
  belief is wrong.
* **The DHCPv4 decoder's dependency subtree is 54 crates counting
  `dhcproto` itself.** The lockfile went from eighty-eight packages
  to a hundred and forty-five when `teneral-dhcp` took it. Most of
  that arrives through `hickory-proto`, which the decoder takes
  non-optionally for its domain-name options, and with it a URL
  parser, the ICU normalisation and property tables, and an Android
  binding that never builds on Linux. "Most" is an understatement:
  fifty-two of the fifty-four are in `hickory-proto`'s own subtree,
  and the only two that are not are `dhcproto` and its macro crate.
  Measured on 2026-11-27 with `cargo tree` in the build image, by
  crate name. The plan first said fifty-seven, and a figure of
  twenty-seven for the DNS and Unicode share was this session's own
  mistake -- the count of names matching a pattern it had written
  rather than of crates reachable through the library. `make deny`
  passes with `exceptions` empty, so no licence decision was dodged,
  and phase 6 wants that library anyway, so it arrives a phase early
  rather than needlessly. The alternative is a hand-written decoder
  with no dependency. It would cost writing again the part of this
  crate where the risk is -- the option records and their
  concatenation rules, where the `hlen` defect lived -- and would
  need the malformed corpus to carry the weight the library's own
  tests now share. **The saving has since disappeared, which is the
  answer rather than a deferral.** The DNS front-end takes
  `hickory-server` with the one feature its forwarder needs, which
  depends on `hickory-proto` and resolves to the same version, so that
  subtree is in the tree whether or not the DHCPv4 decoder uses it:
  replacing `dhcproto` by hand would now save two crates rather than
  fifty-four. Do it only for the parsing risk, not for the dependency
  count.
* **The test directory and clock helpers exist in three places.**
  The sweeper added a third hand-rolled copy of the temporary
  directory and the injectable test clock, beside the store's and the
  API's. Hoisting them means a test-support feature on
  `teneral-store` that two other crates adopt, which is a change to
  a crate whose feature list the build deliberately polices, so it was
  not done in a step whose subject was a timer.
* **An offer's lease term is the network's full one, and a shorter
  one would need a measurement first.** A DISCOVER writes a lease for
  the whole lease time before the OFFER is sent, so an unauthenticated
  host that varies its `chaddr` consumes one pool address per packet
  and holds each until it lapses. Most servers hold an offered address
  for a short reservation that the REQUEST then extends, which is the
  shape to copy -- but what dnsmasq does with an offer no client
  accepts was not measured, and there is no provenance row for it, so
  changing the term now would be inventing a behaviour rather than
  matching one. The exposure is documented in `docs/dhcpv4.md`. Measure
  it the next time the lab is up: offer, never accept, and watch the
  lease file and the pool.

* **Every datagram enumerates every interface on the host.** Answering
  one request calls `getifaddrs`, which dumps every interface and
  address the machine has, so the cost of answering scales with the
  host rather than with what is served -- on a hypervisor with
  thousands of taps, which is the stated consumer, that is a dump per
  packet on a loop that answers strictly in turn. Reading the address
  afresh for every request is the right invariant and should stay;
  asking about one interface instead of all of them is the fix, with
  `SIOCGIFADDR`/`SIOCGIFNETMASK` on the socket already held, or a
  netlink request filtered to that ifindex. Note that the ioctl
  reports one address only, so keeping the "more than one address is a
  refusal" rule needs the netlink form.

  **Still open, and now also a channel round trip -- measured, and
  not material.** The namespace datapath did not change what is
  asked, only who asks it: `getifaddrs` answers in the calling
  thread's namespace, so the call moved on to the namespace's own
  thread and the datapath asks it over a channel, once per DHCPv4
  request. The ioctl route was considered and refused for the reason
  above -- it cannot report that there were several addresses, so it
  would turn a refusal into a confident wrong answer -- which leaves
  the netlink form as the only fix that keeps both properties, and
  it would now also remove the round trip. The round trip was
  measured rather than assumed: paired arms with their order flipped
  between rounds, under about 55 microseconds per request, and the
  measurement cannot tell it from zero. So the condition for taking
  the netlink alternative is not met, and what remains is the
  original complaint, unchanged: answering one request still dumps
  every interface the namespace has, which on a hypervisor with
  thousands of taps in one namespace is a dump per packet. A netlink
  socket opened inside the namespace and kept would close both
  halves at the cost of either a dependency or hand-parsing a kernel
  protocol, which is a trade to make on a measurement of that
  deployment rather than on this one.

* **The packet socket is opened eagerly, so no end-to-end DHCP test
  runs in CI.** `datapath::open` opens the `AF_PACKET` socket when the
  interface is opened, which needs `CAP_NET_RAW`, which the build
  container does not have -- so a test that served DHCP over loopback
  and asserted an answer came back cannot start, although two of the
  three delivery paths need no packet socket at all. Opening it on the
  first reply that needs it would let a daemon test attach loopback,
  serve at a kernel-chosen port, send an INFORM and a renewal, and
  assert the options came back. That is the largest untested surface
  the front-end has: the lab covers it, and the lab is not CI.

* **A `ciaddr` the protocol forbids is still answered to.** RFC 2131
  section 4.1's rule for addressing a reply turns on `ciaddr` alone,
  and this front-end implements it that way: a non-zero `ciaddr` is
  unicast to before the broadcast flag or the offered address are
  looked at. But a client in INIT state MUST send `ciaddr` as zero, so
  on a DISCOVER -- and on a REQUEST in SELECTING or INIT-REBOOT -- a
  non-zero `ciaddr` is a field only a non-conforming or hostile sender
  fills in, and the result is that a sender on the link can make the
  server unicast a ~300-octet reply to any on-link address it names.
  The victim drops it, the transaction id not being its own, so the
  amplification is about one to one. The fix is to take `ciaddr` only
  from the message kinds whose state may set it -- a REQUEST with no
  server identifier, an INFORM, a RELEASE -- and every narrowing of
  that shape is a new addressing rule rather than section 4.1's, so it
  needs a provenance row and a measurement of what the reference
  implementation does with each of those messages. Measure it with the
  lab up; do not narrow it blind, because the obvious narrowings either
  break the INFORM path or unicast above IP to an address the client
  does not hold yet.

* **A renewal that also names a server identifier is refused.** The
  dispatch branches on the server identifier alone, so a REQUEST
  carrying both it and a non-zero `ciaddr` takes the selecting path,
  finds no option 50, and gets a NAK. RFC 2131's table says a RENEWING
  request MUST NOT set the server identifier, so the refusal is
  conformant -- but clients that do it exist, and the cost is a NAK
  that drops a working client to DISCOVER. It is also a wire-visible
  refusal with no provenance row behind it. Measure what dnsmasq does
  with that message and then either fall through to the renewing path
  or keep the NAK with the row that justifies it.

* **A cut or looping alias chain logs a line per query, and the
  write path could refuse the loop instead.** `chase` warns each
  time a chain loops or hits the eight-hop bound, and both are
  persistent misconfigurations, so the journal grows at whatever rate
  clients ask. The DHCPv4 relay path solves this shape with a
  remembered set, but that path owns a mutable decider where a zone
  handler is shared behind an `Arc` and answers from `&self`, so the
  same fix would put a lock on the busiest read there is for a
  misconfiguration that should not exist. The better fix is at the
  write path: every name holds at most one alias, so the alias graph
  is functional and a bounded walk from a new edge's target either
  terminates or returns to the name being written, which makes a loop
  completely detectable where the operator is standing. That is an
  API behaviour change -- a write that is accepted today -- so it
  wants its own change rather than a review round's. The depth bound
  is not symmetrical: adding an edge can lengthen a chain whose head
  is an unbounded fan-in away, so the eight-hop warning stays.

* **One resolver, cache and connection pool per forwarded name per
  network.** `forwarder_for_name` builds a whole
  `ForwardZoneHandler` for each distinct forwarded name and the
  catalog does it per network, where the whole-network forwarder
  costs one per network. The isolation argument is why nothing is
  shared across networks and it is not in question; what is unmeasured
  is the per-handler footprint. For the household this was built for
  the count is one or two. For the cloud consumer phase 9 names it
  could be thousands in one process, so the footprint wants measuring
  before that phase commits to the shape, and if it matters the
  sharing that preserves the property is one resolver per distinct
  resolver *set* within a network.

* **An alias at the name a zone's apex NS gives is accepted, and
  RFC 2181 forbids what it makes.** `ns.<suffix>` answers an address
  the front-end derives, and a record an operator writes there wins
  over it. Where that record is a CNAME, the zone publishes an NS
  pointing at an alias, which RFC 2181 section 10.3 forbids; and the
  derived address cannot simply be added beside it, RFC 1034 section
  3.6.2 allowing nothing beside a CNAME. So the daemon answers the
  alias as written and `docs/dns.md` says what the operator has
  made. The fix is a refusal on the write path -- a CNAME at the
  name a zone of the network derives its name server from -- which
  is an API behaviour change on a write accepted today, and it wants
  the same treatment as the alias-loop refusal above: one change,
  not a review round's. The store already holds the labels
  (`DERIVED_LABELS`), so it has what the refusal needs.

* **The retained captures have one copy, on a path named for not
  being backed up.** Every observed row added in phase 5 cites a pcap
  by name and digest, and all six live in one directory under
  `/srv/nobackups` on one host. The rule that a measurement is only
  worth citing if it is kept is therefore resting on files nothing in
  the repository can check are still there. The lab write-up is in an
  LFS repository already, which is where they belong; moving them
  there and recording the location in the write-up would make a digest
  something a later reader can verify rather than take on trust.

* **A namespace that appears or disappears while the daemon runs is
  not served and not noticed.** The interfaces a daemon serves, and
  the namespaces it enters, are resolved once from its command line.
  Deletion cannot be detected cheaply and is not attempted: a
  namespace lives while anything references it, this daemon's thread
  stands in it and its sockets are inside it, so after `ip netns del`
  the daemon goes on serving a namespace `ip netns list` no longer
  shows and does not serve a new one of the same name. Both halves
  are stated in `docs/namespaces.md` because an operator will meet
  them. Closing them means deciding how a namespace is noticed, what
  closes when one goes, and what tells the daemon -- which is phase
  9's, because phase 9 is where a consumer that creates and destroys
  networks at runtime appears, and designing it before that would be
  designing against a guess.

* **The backend gate has never been tested against the deployment it
  was written for.** `docs/binding-store.md` now carries the figure
  at which SQLite stops being the answer, and the figures behind it
  were taken on two shared vCPUs serving three networks -- a floor,
  and a small one. Its first two clauses are rates a deployment can
  count against itself and its third is not a rate at all. What
  nobody has done is count: phase 9 should take a real Shaken Fist's
  busiest second -- lease grants and queries both -- and say which
  clause, if any, it reaches. The gate's value is that the answer is
  then an arithmetic comparison rather than an argument, and its risk
  is that a reader takes the numbers for ceilings, which is why both
  qualifications are written beside them.

* **Phase 7a's fourth review round was never answered, and its six
  findings are recorded here.** The round arrived on pull request 22
  after the third round's reply and before the merge, and nothing in
  that phase answered it; phase 8's survey found it. None of the six
  is a defect in what 7a shipped, and the two informational halves of
  the round confirmed the write-path collision matrix and the option
  encoder's length obligation. Each finding with its verdict:

  1. **A forwarded name inside a zone published under `in-addr.arpa`
     sends a PTR upstream** (`consider`, and the only one with a
     consequence worth acting on). Nothing refuses a zone suffix
     inside the reverse name space, a forwarded name inside such a
     zone passes every refusal, and the catalog then holds a
     forwarder deeper than both the private reverse handlers and the
     arrival prefix's own -- so the label walk reaches it first and
     a PTR for an address the interface serves leaves the box. That
     contradicts `docs/dns.md`'s "Never forwarded either way" and
     `ARCHITECTURE.md`'s "without ever forwarding one", both stated
     without qualification. Operator-reachable and not
     client-reachable, and it needs a configuration nobody has asked
     for. Filed as issue #45: the fix is a refusal on `create_zone`
     for a suffix inside `in-addr.arpa` and `ip6.arpa`, which closes
     the class in one place and keeps both documents true, with a
     test either way.
  2. **An alias chase does not consult the forwarders** (`doc`). The
     chase resolves each hop against the store rather than through
     the catalog, so where an operator has forwarded `kettle.lan`
     and aliased `www.lan` to it, the first name is forwarded and
     the second is answered locally. It is the safe direction --
     nothing leaves the box that was not meant to -- and it is
     written down nowhere. Filed as issue #46: a paragraph in
     `docs/dns.md` beside the existing one about a forwarded name
     reaching a projection, and a test pinning whichever reading is
     intended.
  3. **A chase whose target is the derived apex NS name returns the
     alias alone** (`consider`). The derived address is produced on
     the direct path and not in the chase, so `alias.lan CNAME
     ns.lan` answers with no address where a direct query for
     `ns.lan` answers the arrival interface's. A resolver recovers by
     re-querying, so the outcome is correct and slower. Not taken:
     nothing points an alias at a zone's own name server, and it is
     two lines of code or one of prose whenever somebody cares.
  4. **`docs/dhcpv4.md`'s opening sentence denied the derived
     options the front-end serves** (`doc`). It said the front-end
     serves no option outside the seven an operator can configure,
     which excludes the nine derived ones the page's own table is
     about; `ARCHITECTURE.md` had it right. **Fixed in phase 8**,
     which was editing that page, along with the review's second
     half: the table has a row per option the front-end *can* send,
     and nine is the shape of an answer with nothing configured.
  5. **A chase's per-hop cost scales with the number of zones when a
     hop resolves to a projection** (`consider`). Each hop reads the
     record table once per zone before reaching the binding and
     lease paths, and a chase may do that eight times; 7a's measured
     1817 queries a second was taken on a one-zone network whose
     chase ended at address records and never entered the loop. Not
     taken: the loop predates 7a, the worst case measured is still
     cheaper than the NXDOMAIN phase 6 shipped, and the structural
     fix -- one read across all of a network's candidate names --
     wants a measurement of the twelve-zone shape first. What is
     true and worth repeating is that the figure does not say which
     shape it was taken on.
  6. **The derived-label reservation short-circuits the
     static-record branch** (`consider`). Where an operator has
     written a record at `ns.<suffix>` and a client also asks for
     `ns`, the DHCPv4 note names the derivation rather than the
     record. The client's outcome is identical and correct. Not
     taken: the reservation is checked first on purpose, it holds
     whatever else is true, and the cost is an operator reading one
     reason where two apply.

### Bugs fixed during this work

This section should list any bugs we encounter during development
that we fixed. You should also scan the project's issue tracker,
where one exists, for directly related issues that we should
either resolve as part of this master plan or at least be aware of
while planning it.

...

### Back brief

Before executing any step of this plan, please back brief the
operator as to your understanding of the plan and how the work you
intend to do aligns with that plan.
<!-- shared-block-end -->
