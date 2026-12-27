# Development

How to build, lint and test teneral, what CI runs, and which parts of
the arrangement live in GitHub's settings rather than in this tree.

The build, the lint suite, the licence gate and the CI lanes are all
in the tree, and `shakenfist/teneral` now exists on GitHub, so they
run. What is still not in place is part of the GitHub-side half of the
arrangement -- the branch ruleset, the merge queue and the release
environment -- which the section on what is still waiting describes;
the exported snapshot under `.github/exported-config/` is the record
of what is actually configured. The
[implementation plan](plans/PLAN-teneral-implementation.md) tracks
the rest.

The workspace has five members. `teneral-store` is the binding
store; [binding-store.md](binding-store.md) describes what it holds
and why. `teneral-api` is the control plane over it -- the schema,
the server and the client -- and [control-api.md](control-api.md)
describes it. `teneral-dhcp` and `teneral-dns` are the DHCPv4 and DNS
front-ends, each depending on the store and not on the API;
[dhcpv4.md](dhcpv4.md) and [dns.md](dns.md) describe them. `teneral`
is the daemon, with client subcommands that reach every
operation in the schema, and it carries the differential rig. Every
`make` target below acts on the whole workspace, so none of this is
per-crate.

`make test` runs in a container with `--network none`, as the invoking
uid and with no added capabilities. It cannot open a socket below the
IP layer -- `socket(AF_PACKET, ...)` returns `EPERM` -- and it has one
interface, loopback. So the half of the datapath that reaches a client
with no address is not exercised by the repository's own test target:
everything that decides what a client is told sits above that line and
is tested, and the reply path is proved in the lab with a real client.
What the test target *can* do is bind a privileged port. The container
has a network namespace of its own, where
`net.ipv4.ip_unprivileged_port_start` is zero, so an unprivileged uid
binds port 67 there. The daemon's `--dhcp-port` exists because a test
must not take a well-known port -- it would collide with the next test
and with whatever else is on the machine -- and not because it may not.
Do not read the host's setting of that sysctl as the container's.

The DNS front-end is in the happier position, and the same two facts
are what bound it. Nothing it does needs a socket below the IP layer,
so its whole datapath is reachable from the repository's own tests: a
test binds a UDP socket or a TCP listener on loopback, at a privileged
port if it wants one, and compares the bytes that come back. What
`--network none` forbids is reaching anything off the host, so **no
test may reach a real upstream resolver** -- a forwarder test carries
its own stub upstream, which it binds itself. The stub binds a
*distinct loopback address* on port 53 rather than an ephemeral port,
because an upstream resolver in the store is keyed by network and
address with no port column, so a resolver is always reached on 53;
`127.0.0.0/8` is all local, so `127.0.0.2:53` and `127.0.0.3:53` are
two stubs for two networks. Each stub records the names it was asked,
so a test that proves a query never left asserts on that rather than
on the absence of an answer -- otherwise it would pass just as well
with the stub unreachable.

Entering a network namespace cannot be tested here either, and for
both of the same reasons at once: the container has a namespace of its
own with nothing to enter, and no capability to enter one with. What
`make test` does cover is the whole protocol the namespace's thread
answers over -- its lifecycle, every refused name, creating a socket,
reading an address, and a thread reporting its own failure -- driven
by a thread that enters nothing, which is why that one `setns` call is
a private function of its own with one caller. The call itself is
proved in the lab. See [namespaces.md](namespaces.md).

One property cannot be tested here at all: the reply path of two
served interfaces holding the same address. The container has one
interface, so the measurement that two sockets need
`SO_BINDTODEVICE` to share an address and port, and that the device is
also what decides the egress, was taken in the lab
(`sock-same-address-port-needs-bindtodevice`) and cannot be reproduced
by `make test`. It is the one thing in this front-end that review did
not catch and the lab found on its first run.

## Rust is built in Docker, not on the host

A rustup-managed toolchain is deliberately not installed on the
development machine, which runs several Rust projects at different
toolchain versions. (A distribution Rust happens to be there; it is
not what this project builds with, and no `cargo` command here is
meant to find it.) The build happens inside a container image the
repository defines, following the pattern
[ryll](https://github.com/shakenfist/ryll) and
[instar](https://github.com/shakenfist/instar) already use: a
`Makefile` wraps `docker run` so that `make lint`, `make build` and
`make test` work the same on a laptop and on a CI runner.

`make help` lists the targets. `make image` builds the image,
`make fetch` populates the dependency cache with the network on, and
every compile target then runs `--frozen` and `--offline` with that
cache mounted read-only, because a dependency's `build.rs` runs
arbitrary code. `make lock` is the only target allowed to write
`Cargo.lock`, so taking a new dependency is a deliberate step rather
than a side effect of a build. In CI the cache has to live outside
the checkout, which `actions/checkout` cleans on every run; override
`CARGO_CACHE` to move it.

The toolchain is pinned once, by the image tag in the `Makefile`.
There is deliberately no `rust-toolchain.toml`: it makes rustup try
to sync a channel, which fails in a container with no network. The
language floor is `rust-version` in `[workspace.package]`, so a
too-old toolchain fails with cargo's own MSRV error instead.

The image also carries `protobuf-compiler`, because
`teneral-api/build.rs` runs `protoc` over
`teneral-api/proto/teneral.v1.proto`. It is installed when the image
is built -- the one place allowed to reach the network -- since every
compile target runs with no network and a build script that had to
fetch a compiler would fail there. **The generated Rust is never
committed.** It is written to `OUT_DIR` on every build, and cargo
reruns the script when the schema changes, so editing the schema and
running `make build` or `make test` is all that regenerates it; a
second copy in the tree would be a copy that can disagree with the
first. After changing the Dockerfile, `make image` rebuilds the
image. That the reference page lists every operation in the schema,
and no others, is checked by `scripts/check-api-docs.sh`, which is a
hook gated on the schema and the page; it can be run by hand over
copies of either, which is how its own failure is checked.

`unwrap_used` is `deny` in `[workspace.lints.clippy]`, and every
crate inherits it with `[lints] workspace = true`. A root
`clippy.toml` sets `allow-unwrap-in-tests = true`, so test code is
exempt. `deny` rather than `warn` is chosen so that a bare
`cargo clippy`, and an editor running clippy as you type, report the
call as an error the moment it is written rather than as one more
line of yellow met at push time. It is a clippy lint, so no
`cargo build` evaluates it at any level.

`too_many_lines` is `warn` in the same table, with
`too-many-lines-threshold = 150` in `clippy.toml`. The number was
counted rather than chosen: on 2026-12-02 the workspace had 2,029
functions, of which thirteen were over 100 lines, five over 150 and
one over 200. Clippy's own default of 100 would have opened with
thirteen exemptions, and a lint that opens with thirteen exemptions
is one people learn to switch off; 150 opened with five, each a
function whose length is a count of the things it enumerates. The
distribution is recorded in `clippy.toml` beside the number, so the
next person to move it can see what it was measured against --
re-take the measurement rather than adjusting the number until
today's code fits.

`warn` rather than the `deny` above, because this one is a
judgement: a long function is sometimes the right answer, where an
`unwrap()` on packet-derived data never is. `-D warnings` in
`make lint` makes both of them block the gate either way.

An exemption is `#[expect(clippy::too_many_lines, reason = "...")]`
and never `#[allow]`. rustc warns when an `expect` is unfulfilled,
so shortening the function under the threshold removes its own
exemption; an `allow` would sit there for ever as a licence for the
function to grow back. The five that exist are in
`teneral/src/client.rs` and three behaviour suites, and each reason
says what the length is a count of.

`make test` runs the workspace's tests, among them the differential
rig that compares teneral's bytes with a captured dnsmasq exchange.
[The differential rig](differential-rig.md) describes what a case
asserts, why each one names a row in the
[provenance record](provenance.md), and why its corpus is captured
in a lab rather than from a dnsmasq the rig runs itself.

## Linting

```
pre-commit run --all-files
```

That is the whole gate, and it is what `.github/workflows/ci.yml`
runs. No gating lane names a linter directly, so a hook added to
`.pre-commit-config.yaml` is enforced on the next pull request without
a CI change, and CI cannot end up checking something different from
what a developer's commit checked. The one check CI runs that a
developer's commit does not is the advisory half of `cargo deny`,
which is in a scheduled lane that gates nothing, for the reason
below.

The hooks today:

| Hook | What it reads |
|------|---------------|
| `rust-check` | The workspace, when a `.rs` file changed: `cargo fmt --all --check`, then `cargo clippy --workspace --all-targets -- -D warnings`. |
| `cargo-deny` | `Cargo.toml`, `Cargo.lock` and `deny.toml`, for licences, bans and sources -- so a change to the policy is checked by the policy. |
| `wrapped-strings` | The `.rs` files that changed, for a string literal wrapped across source lines without the `\` that joins them -- which leaves a run of spaces in the middle of a user-visible message that nothing else in this suite can see. |
| `store-trait` | `teneral-store/src/store.rs`, for the two things about the shape of its traits that fail silently when they are broken. |
| `api-docs` | `teneral-api/proto/teneral.v1.proto` and `docs/control-api.md`, for an operation one of them has and the other does not. |
| `source-size-ratchet` | Every tracked source file, against the lengths recorded in `tools/source-size-baseline`: a file listed there may grow 5% past its entry and no further, and no file may newly cross 1,500 lines, unless the same commit edits the baseline. The tool has a second, comment-block half, held to `tools/comment-block-baseline` with no headroom. |
| `actionlint` | The workflow files, including their embedded shell. Its runner-label list is `.github/actionlint.yaml`. |
| `trailing-whitespace`, `end-of-file-fixer`, `check-yaml`, `check-merge-conflict` | Everything, except that the two rewriting hooks skip weAudit's review marks under `.vscode/`, which are generated without a trailing newline. |
| `shellcheck` | Shell under `scripts/` and `tools/`, with `-x` so a sourced sibling is followed. |
| `gitleaks` | The working tree, for credentials. |
| `skillsaw` | The agent context -- `AGENTS.md` and anything else an agent is handed -- for malformed structure, smuggled instructions and pasted secrets. |

The two Rust hooks call the `Makefile` through
`scripts/check-rust.sh`, so they run in the build image rather than
on the host and there is one description of how a container is
started. Each is gated on the files it has an opinion about: starting
a container costs seconds, and a hook that does it on every unrelated
commit is a hook people learn to skip.

`wrapped-strings` is the one hook here that reads neither Rust as a
language nor a file as a whole: it looks for a run of spaces between
two word characters inside a `.rs` file, which is what a literal
wrapped without its `\` leaves behind, and which no formatter
produces. Two such literals reached one pull request -- the detail of
an API refusal and a line of the daemon's log, both user-visible text
in a stream documented as one line per message -- and neither rustfmt,
clippy nor the tests over those messages noticed, because a test that
asserts a message `contains` a value is satisfied by a message with a
gap in it. A line that aligns something inside a literal on purpose
and trips the check anyway says `aligned-on-purpose` in a comment on
the same line.

`store-trait` reads the binding store's traits and asserts the two
things about their shape that fail silently when they are broken: that
every method names the network it applies to unless the trait's own doc
comment enumerates it as store-global, and that every mutating method
returns the position it was assigned rather than nothing. It reads the
enumerated exceptions out of the doc comment itself, so the list a
reader sees and the list the script trusts cannot drift apart, and it
reports an enumerated name that is no longer a method there.

`store-trait` and `api-docs` are the two hooks that parse a file with
`awk` rather than with the tool that owns it, which is adequate for a
trait of declarations and for one table on one page and is not a thing
to put in front of every commit: both are gated on exactly the files
they read, so a commit that touches neither does not start them. Both
take their paths as positional arguments in a fixed order, so neither
is handed the staged file list -- `api-docs` given a page alone would
read that page as the schema. That is also how each one's own failure
is checked: point it at a copy with a method's network parameter or a
table's row removed, and it reports that one name.

`source-size-ratchet` is this repository's copy of the fleet
template in shakenfist/development's
`templates/source-size-ratchet/`, and `tools/source-size-ratchet.py`
is byte-identical to it: the threshold is a constant in the script
rather than a flag precisely so that one review of the template is a
review of every copy, and a copy differing by a byte would have to be
read again everywhere it is carried. It is plain text scanning
(line counts and a per-line comment-block detector), so it needs no container and
takes well under a second, which is why it is `always_run` rather than
gated on a path -- the baselines and the exclude files change its
verdict as much as the source does.

`tools/source-size-baseline` is the list of files that already owe a
reason to stay whole, not an endorsement of their length. An entry is
a floor with 5% headroom above it (truncated): growth inside that
needs no edit, and the hook prints a note. Shrinking one needs no
hand edit either: `--update` lowers entries and drops files that
have fallen under the threshold, and never raises one. Growing one
past its headroom is a hand edit in the pull request that does it,
which is the whole mechanism -- a file over 1,500 lines rarely got
there in one change, and a reviewer scoped to a diff cannot see
growth spread across fifty of them.

The tool also carries a second ratchet, on comment blocks longer than
15 lines (`BLOCK_THRESHOLD`), measured per file as the total of its
oversize blocks and its longest block, against
`tools/comment-block-baseline` and `tools/comment-block-exclude`. A
blank line does not end a block. Only line comments (`//`, `#`) are
counted: `///` and `//!` doc comments, `/* */` blocks and docstrings
are exempt, so a long `//` block can leave the number by becoming a
`///` block without a reader noticing any change. **It is enforced here:**
lengthening an oversize block, or adding one, fails the hook until
that file's entry in `tools/comment-block-baseline` is raised by
hand, with the reason in the pull request description. The baseline
was written from the tree as it stood on adoption and is a starting
point rather than an endorsement of those blocks. `--update` lowers
entries as blocks shrink and never raises one. `--report` lists the
blocks without judging them. The pass counts length alone, so a
file-header rationale block counts even though the shared rule only
flags a long block over a short body; raising an entry for one is an
ordinary outcome, not an admission of over-commenting.

Files copied byte-for-byte from shakenfist/development's templates
are listed in `tools/comment-block-exclude` and not measured, because
their comments can only change upstream. A copy edited away from its
template belongs in the baseline instead, including one whose only
local edit is a settings block: a re-sync that lengthens its shared
header is expected to raise that entry by hand.

`cargo deny`'s advisory check is deliberately not a hook. Its answer
changes when somebody publishes to the RustSec database, so as a
commit hook it would fail a commit touching no Rust at all, for a
reason the committer did not cause. `make deny-offline` is the half
that is a function of `Cargo.lock` alone and so is reproducible; the
full `make deny` runs in `supply-chain.yml` instead.

## What CI runs

Every workflow runs on the Shaken Fist self-hosted runner pools. The
labels this repository uses are declared in `.github/actionlint.yaml`,
so a typo or a retired image fails the lint rather than leaving a job
queued forever.

| Workflow | Trigger | What it does |
|----------|---------|--------------|
| `ci.yml` | Pull requests to `develop`, `merge_group`, and `workflow_dispatch` | Two tiers, described below: the `pre-commit` suite and a debug build on a pull request, the test suite on a merge-queue entry, and the automated reviewer once the lint passes. |
| `supply-chain.yml` | Weekly, pull requests, and `workflow_dispatch` | `make deny` -- every cargo-deny check, advisories included. It appears in no `needs:` list and gates nothing: an advisory published between a pull request opening and its merge is not that pull request's fault, and a gate on it would eject a queue entry for something the author did not cause. |
| `codeql-analysis.yml` | Pushes to `develop`, pull requests, and weekly | GitHub's code scanning. The file is the fleet template verbatim and pins no languages; CodeQL's own autodetection finds Rust. |
| `release.yml` | Tags matching `v*` | The release gate and build. See [releasing](releasing.md). |
| `prune-reviews.yml` | Pushes, and daily | Retires review marks whose file has changed since it was read, and imports shakenfist/development's reviews of the template files copied from there. It has run and pushed; the GitHub-side configuration it wants is described below. |
| `secret-scan.yml` | Pull requests, pushes to `develop`, and `workflow_dispatch` | `gitleaks` over the branch and the history behind it. Separate from `ci.yml` because it needs the push trigger, and because it must read the prose a path filter would skip. |
| `export-repo-config.yml` | Daily | Exports this repository's GitHub settings and opens a pull request when they have changed, so the settings below are reviewable in version control. |
| `pr-re-review.yml` | Comment `@shakenfist-bot please re-review` | Another pass of the automated reviewer on a pull request. |
| `pr-retest.yml` | Comment `@shakenfist-bot please retest` | Re-dispatches the test workflow without a new commit. |

`ci.yml`'s two tiers are `lint` and `build` on `pull_request`,
gating `Can enqueue`, and `test` on `merge_group`, gating
`Can merge`. `Can see status` runs on every event and depends on
nothing, so a required check always reports. `workflow_dispatch`
runs both tiers, which is what makes `pr-retest.yml` a full retest.
`test` is in the merge tier for what the suite becomes rather than
what it is: `build` and `lint` already compile the workspace and
`clippy --all-targets` type-checks the test targets, so what `test`
adds is *running* them, and the growth in it is the differential
comparisons against a captured corpus.

A `check_paths` job detects changes that cannot affect the build, and
`build` and `test` skip them -- a skipped job satisfies a required
check, which a trigger-level filter would not. `lint` deliberately
does not consume the filter: it runs the whole `pre-commit` suite,
most of which reads human-written text, so a documentation-only
change is exactly the change those hooks exist to catch, and
filtering it would skip the only check such a change has. The
reasoning behind the fleet's shape is in shakenfist/development's
[expensive-lane-path-filter](https://github.com/shakenfist/development/blob/main/docs/audits/expensive-lane-path-filter.md)
and
[merge-group-cancellation](https://github.com/shakenfist/development/blob/main/docs/audits/merge-group-cancellation.md)
criteria.

These lanes do run now: the repository exists, pull requests have been
opened against `develop` and merged, and `export-repo-config.yml` and
`prune-reviews.yml` have both pushed changes of their own.
`release.yml` is the one that is still unexercised, there being no
tag. `actionlint` checks every workflow's structure, its embedded
shell and its runner labels, which is all that checks the logic of a
lane nothing has triggered yet.

## Dependency updates

Renovate does not run from a workflow in this repository. It runs
centrally, from `shakenfist/development`'s fleet runner, over every
repository in the organisation, and `renovate.json` extends that
repository's `renovate-fleet` preset, which holds the shared policy:
the schedules, the `minimumReleaseAge`, automerge off, the pre-commit
manager and digest pins for third-party actions. [The Renovate
audit](https://github.com/shakenfist/development/blob/main/docs/audits/renovate.md)
describes the runner, its cadence and the preset.

`Cargo.lock` refreshes need a Rust toolchain, which the deleted
workflow installed for itself. The fleet runner installs one on every
run, for the several Rust repositories it covers, so nothing here has
to; a `rust-toolchain.toml` in the tree still wins over it.

`renovate.json` carries nothing beyond the preset today. A rule that
is genuinely specific to this repository -- a `customManagers` entry
for the toolchain tag in the `Makefile`, which Renovate cannot
otherwise see, is the one this tree will want -- belongs beside the
`extends`; anything the fleet shares belongs in the preset upstream. What must
not come back is a per-repository Renovate workflow: two Renovate
instances over one repository race on branch creation, and the
consistency audit fails a repository that carries one.

## Settings that are not in this tree

These are configured on GitHub. `export-repo-config.yml` snapshots
them daily into `.github/exported-config/`, which is how a change to
one becomes visible here -- and that snapshot, not this table, is the
record of what is set today. It currently reports no ruleset at all
and `delete_branch_on_merge` off, so those two rows below are what is
wanted rather than what is set.

| Setting | Value | Why |
|---------|-------|-----|
| Default branch | `develop` | The fleet convention for an active project. |
| `RETEST_WORKFLOW` repository variable | `ci.yml` | `pr-retest.yml` is copied verbatim from the fleet template and defaults to a `functional-tests.yml` this repository does not have. Without the variable, a retest request fails and says so on the pull request. |
| Delete branch on merge | On | |
| Secret scanning and push protection | On | |
| Branch ruleset on `develop` | Required reviews and required status checks | The checks to require are `Can see status`, `Can enqueue` and `Can merge`, which is what makes the merge queue work. |

Secret scanning and the ruleset are only visibly working once
something has tripped them, which a pull request does. Separately, a
scheduled workflow that has never succeeded looks exactly like one
nobody has needed yet, and the fleet has lost a week to that before,
so `export-repo-config.yml` is worth dispatching by hand and
confirming once; it has since pushed a change of its own, which is
the confirmation. The reasoning is shakenfist/development's
[scheduled-workflow-health](https://github.com/shakenfist/development/blob/main/docs/audits/scheduled-workflow-health.md)
criterion, which reports a workflow that has never succeeded on the
default branch and has failed three times unattended.

A merge queue is required of a repository that publishes releases,
and `ci.yml` reports through the gates it needs, so enabling it on
`develop` is one of the steps waiting below. `max_entries_to_build`
and `min_entries_to_merge` are both `1`; the
reasoning is in shakenfist/development's
[merge-queue-config](https://github.com/shakenfist/development/blob/main/docs/audits/merge-queue-config.md)
criterion.

## Review tracking

Human review tracking, from shakenfist/development's
[`review-tracking`](https://github.com/shakenfist/development/tree/main/templates/review-tracking)
template, records which source files a person has actually read, as
distinct from which ones a tool has checked. The file half is here:
`.github/workflows/prune-reviews.yml` and the two scripts under
`tools/` are byte-for-byte copies of the template, the scope policy
in `.vscode/review-scope.toml` and the `.gitignore` entry for
weAudit's per-session day log are this repository's own, and
`REVIEWS.md` is generated by `./tools/review-tracking.sh regen`, and
it reports how many of the in-scope files are currently reviewed.

The other half is configuration on GitHub: an environment whose
deployment-branch policy is what keeps the push credential unreadable
from any other branch, and -- only where the default branch's ruleset
requires a pull request -- an App, its key in that environment, and a
bypass for it on the ruleset. `prune-reviews.yml` has run and pushed,
so stale marks are pruned and shakenfist/development's own reviews of
the template files copied from there are imported; the ruleset half is
not needed until a ruleset exists.
The steps and their exact commands are in shakenfist/development's
[code-review-tracking](https://github.com/shakenfist/development/blob/main/docs/code-review-tracking.md).

## Still waiting on GitHub-side configuration

The repository exists and its lanes run, but three pieces of the
arrangement are not set up, and the exported snapshot above is what
says so: the branch ruleset on `develop` requiring the three gating
checks; the merge queue that ruleset makes work; and, for releases, a
`release` environment with required reviewers deploying only from
`v*` tags and a tag ruleset restricting who may create one.
[Releasing](releasing.md) links the fleet's setup document for the
last two. None of it is an oversight and none of it has been worked
around.

## The fleet conventions themselves

Teneral is not yet in scope for shakenfist/development's weekly
consistency audit. The criteria it will be measured against are
specified in
[`docs/audits/`](https://github.com/shakenfist/development/tree/main/docs/audits)
there, one page per criterion, and the templates the fleet copies from
are in
[`templates/`](https://github.com/shakenfist/development/tree/main/templates).
