Thanks for your work on this. I appreciate it. Some final
checks before I push.

## How to use this runbook

This repository is a network service that hands out addresses
and answers name lookups for every client on a segment, and
which deliberately serves many networks from one process. Its
blast radius has three parts, and the briefs below are written
for them:

**A defect is silent.** Nothing here returns an error to a user.
A duplicated lease, a reservation that stopped applying, or a
name answered from the wrong zone surfaces as a client that
cannot reach anything, minutes to hours later, with no stack
trace and usually no log line at the point of failure.

**A defect can cross networks.** One process holds every
network's bindings, and two networks may legitimately use the
same address. Anything touching lookup, dispatch or the binding
store can leak one network's answers into another. Once the
metadata front-end exists, that leak serves another instance's
credentials.

**The input is unauthenticated and hostile.** Every DHCP and DNS
byte arrives from an unauthenticated client. Rust removes the
memory-safety class; it does not remove a parser that trusts a
length field, a lease table that trusts a client identifier, or a
panic that takes the daemon down for every network at once.

The audit splits into two waves:

**Wave 1 -- mechanical.** Lint and the test suites, then
the grep-level checks on the diff. Always run wave 1 first;
wave 2 is only worth spending on if wave 1 passes.

**Wave 2 -- judgment.** Four independent sub-agents that read
code and apply judgment. They can be spawned in parallel.

The management session reviews all findings, fixes any issues,
and confirms the push.

<!-- shared-block: audit-range-rule v1 -->
Audit range (shared block; do not edit -- the canonical copy lives
in shakenfist/development at
`templates/shared-blocks/audit-range-rule.md`):

- Fetch first. The default range runs from the remote-tracking
  default branch to `HEAD`, with three dots. Never diff against a
  local branch: a stale one silently adds other people's work to the
  audit.
- Write each command's range as
  `"${AUDIT_RANGE:-origin/<default-branch>...HEAD}"`, with this
  repository's default branch spelled out. A bare `$AUDIT_RANGE`
  that is unset leaves `git diff` comparing the working tree with
  the index, which is empty on a clean checkout, so every check
  passes over nothing.
- Work that has already landed is outside the default range. Audit
  it from its recorded landings: `<sha>^1..<sha>` for a merge
  commit, `<first>^..<last>` for commits that landed directly. Read
  several landings one at a time and pool the findings, or read the
  union of their diffs. Never use one span from the first landing to
  the last: it also holds unrelated work.
- A sub-agent's shell inherits nothing. Give every reviewer the
  resolved range, or a patch file made from it, including when
  another document sends a reviewer to a brief in this file.
- Every review reports the insertions and deletions it read. An
  empty diff, or totals that do not match the range, means the work
  was not audited, not that it passed.
<!-- shared-block-end -->

Run `git fetch origin` before starting: `origin/develop` is itself
a cached ref that only advances on fetch. Every diff command below
spells that default out. Work that has already landed sets
`AUDIT_RANGE` instead, and a plan whose phases landed as several
merges runs every command once per merge. In the wave 2 briefs the
management session replaces the range placeholder with the resolved
range, tells each agent which range that is, and re-runs, rather
than triages, a report whose totals do not match.

## Wave 1: Mechanical checks

```
pre-commit run --all-files
```

That covers the hooks: rustfmt and clippy over the workspace, the
deterministic half of cargo-deny, actionlint over
`.github/workflows/`, shellcheck over `scripts/` and `tools/`, and
the formatting and whitespace hooks. `ci.yml` runs the same command
on every pull request, so a clean local run is what makes the CI
run boring.

Then the rest of the build, which is the substance of wave 1 here:

```
make lint
make test
make deny
```

`make lint` is `cargo fmt --all --check` and
`cargo clippy --workspace --all-targets -- -D warnings`. Every one
of these runs cargo inside the build image: nothing Rust runs on
the host here, so a bare `cargo` command is the wrong check even
where one would work.

`make deny` is the licence gate as much as the advisory
gate. This project is Apache-2.0 and may not take a GPL or AGPL
dependency even transitively, and `deny.toml` is what proves it;
an inspection of `Cargo.toml` does not, because the problem
arrives through the dependency tree rather than the direct
dependencies. Treat a new advisory exception the same way as a
new `#[allow]`: it needs a comment saying why.

Then the grep-level checks on the diff:

```
# origin/develop is a cached ref: without this a stale clone widens
# the audit silently, even under the range rule above
git fetch origin

# Touched source files long enough for `source-file-size` in 2a
# to be worth raising -- 800 lines to ask the question; without
# a reviewed baseline edit no new file may cross 1500, and a
# baselined one may grow only 5% past its entry. Judging them is
# wave 2's job; this only produces the number, so that the
# judgement is made about a named file rather than left to
# whether anyone happened to notice. wc measures each touched
# file whole, not the branch's hunks, because the block has 2a
# read the files a diff touches: a small addition to a long file
# is how slow growth gets past a review of the diff alone.
# The extension list is this repository's: Rust, plus the Python and
# shell under tools/. --diff-filter=d keeps a deleted path out of
# wc's argv, and the awk drops wc's own total line -- xargs splits a
# long list over several wc runs, each printing one. -z/-0 rather
# than a bare pipe because a path with a space in it would otherwise
# be split, and git C-quotes anything non-ASCII under core.quotePath
git diff --name-only -z --diff-filter=d \
    "${AUDIT_RANGE:-origin/develop...HEAD}" -- '*.rs' '*.py' '*.sh' | \
    xargs -0r wc -l | sort -rn | awk '$1 > 800 && $2 != "total"'

# Panics reachable from network input. A DHCP or DNS parser that
# unwraps is a remote denial of service against EVERY network the
# daemon serves, not just the one that sent the packet -- the
# consolidation that makes this project worth building is also what
# turns one panic into a cluster-wide outage. Hits in tests and
# build scripts are fine; hits under src/ are findings until 2a
# says otherwise.
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" -- '*.rs' ':!*/tests/*' ':!tests/*' | \
    grep -nE '^\+[^+].*(\.unwrap\(\)|\.expect\(|panic!\(|unreachable!\(|todo!\(|unimplemented!\()'

# Slice indexing added in parsing code. `buf[n]` and `buf[a..b]`
# panic on a hostile length field; `get()` and `get(a..b)` return
# None. This is the single most likely shape of a remotely
# triggerable panic in this codebase.
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" -- 'teneral/src/' | \
    grep -nE '^\+[^+].*\[[a-z_][a-z_0-9]*(\s*\.\.|\s*\])'

# New or widened unsafe. Raw sockets, AF_PACKET and setns are where
# this project is tempted; each use needs a SAFETY comment naming
# the invariant it relies on.
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" -- '*.rs' | \
    grep -nE '^\+[^+].*\bunsafe\b'

# New dependencies. Each needs a reason, and `cargo deny` needs to
# have been re-run: the licence risk in an Apache-2.0 project
# arrives transitively, so a new direct dependency is a new subtree.
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" -- 'Cargo.toml' '*/Cargo.toml' | grep -nE '^\+'
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" -- 'Cargo.lock' | \
    grep -nE '^\+name = ' | sort -u

# Protocol behaviour changed without its provenance recorded. This
# repository may not copy GPL code, so every wire-visible behaviour
# traces to an RFC section or to a named observed-behaviour test.
# If the first command prints anything and the second prints
# nothing, that is a finding before the code is even read.
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" --name-only -- \
    'teneral/src/dhcp/' 'teneral/src/dns/' 'teneral/src/tftp/' 'teneral/src/wire/'
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" --name-only -- 'docs/provenance.md'

# Configuration read from a file rather than the API. The decision
# that teneral has no config file is load-bearing: it is what keeps
# the binding store the single source of truth and what removed the
# need to reproduce dnsmasq's option grammar. A file parser
# creeping back in is an architectural regression, not a feature.
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" -- 'teneral/src/' | \
    grep -nE '^\+[^+].*(read_to_string|File::open|/etc/|\.conf|\.yaml|\.toml")'

# Hard-coded addresses, interfaces and ports. A network daemon with
# a baked-in 10.0.0.1, eth0 or :67 works in one deployment and in
# no other. Test fixtures are expected to hit this; src/ is not.
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" -- 'teneral/src/' | \
    grep -nE '^\+[^+].*([0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}\.[0-9]{1,3}|"(eth|ens|br-|veth)[a-z0-9-]*"|:(53|67|68|69|80|547)\b)'

# TODO / FIXME / HACK / XXX, and new suppressions
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" -- '*.rs' '*.py' | \
    grep -nE '^\+.*\b(TODO|FIXME|HACK|XXX)\b'
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" -- '*.rs' | \
    grep -nE '^\+.*#\[allow\('
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" -- 'deny.toml' | grep -nE '^\+'

# Spelled-out plan citations added to code, which the
# `plan-references-in-code` block below makes a finding. Bare labels
# (`D13`, `P7`) are the same finding but too noisy to grep (`4.4.3-P1`
# version strings); the 2a sub-agent finds them. Markdown and plans
# directories, where plans cite themselves, are excluded; the plans
# exclusion needs `glob` magic, without which `docs/**/plans/**`
# matches nothing under docs/plans/. A hit is a candidate for the
# reviewer, not a verdict.
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" -- ':!*.md' ':(exclude,glob)docs/**/plans/**' | \
    grep -niE '^\+[^+].*(\bphases?\s+[0-9]+[a-z]*\b|\bphase-[0-9]+\b|\bdecisions?\s+[0-9]+\b|\bsteps?\s+[0-9]+[a-z]+\b|PLAN-[A-Za-z0-9._-]+\.md)'

# Documentation touched at all (warns if none)
git diff "${AUDIT_RANGE:-origin/develop...HEAD}" --name-only -- 'docs/*' '*.md'
```

Exit condition: wave 1 passes when `pre-commit` is clean and
each grep has either no hits or hits the management session has
looked at and accepted. The greps report; they do not block.

If the diff touches a shared block copied from
shakenfist/development, it is almost certainly wrong: those blocks
are maintained upstream and arrive here by template re-sync, not by
local edit. Revert it and raise the change upstream instead.

If the diff touches `docs/provenance.md`, read the added rows
against the code they claim to cover. A row that cites an RFC the
code does not implement, or an observed-behaviour test that does
not exist in the differential rig, is worse than no row: it
converts an open question into a settled one without settling it.

`REVIEWS.md` needs no change in a pull request that changes code
or documentation: it is generated, and `prune-reviews.yml` is what
retires a mark whose file has changed. That workflow runs on every
push and daily, so `REVIEWS.md` is as current as its last run; if you
need it sooner, `./tools/review-tracking.sh regen` regenerates it.
Either way, do not hand-edit it.

## Wave 2: Deeper review

Only run wave 2 after wave 1 passes.

### 2a. Code quality

| Setting | Value |
|---------|-------|
| Model | opus |
| Effort | high |

Higher than the fleet default for this slot, deliberately. The
characteristic defect in this repository is not ugly code, it is
code that is correct for one network and wrong for two, or correct
for a well-formed packet and a panic for a malformed one. Neither
is visible without holding the lookup path in mind, and neither
shows up as a failing test unless someone thought to write the
second network into the fixture.

**Brief for sub-agent:**

The mechanical sweep has already extracted panics, slice
indexing, `unsafe`, new dependencies, suppressions and
TODO/FIXME comments. Take that report as input, and triage each:
blocking or advisory, and why. It also listed the touched source
files over 800 lines: read each of those whole, not only its
hunks, and judge it against `source-file-size` below.

Then the judgment-level review of
`git diff "${AUDIT_RANGE:-origin/develop...HEAD}"`.

The management session resolves that range placeholder to the
commits it wants audited. Report the insertion and deletion totals
you read; an empty diff means the work was not audited, so stop and
ask the management session for the range rather than reporting a
clean review.

Review for:

- **Per-network or global?** For every piece of state the diff
  adds or changes, decide which it is, and say so. A cache, a
  counter, a lease table, a name index, an option set: if it is
  global and should have been keyed by network, two networks
  using the same address will overwrite each other's answers.
  This is the defect class the project exists to risk, so it is
  the first thing to look for and the one most worth being
  pedantic about. A single-network test passes either way.
- **Does the lookup carry the network all the way down?** Trace
  the diff's path from "a packet arrived on interface X" to "this
  is the answer". The network identity must be an argument, not
  something re-derived halfway down from an address that two
  networks might share. A function that takes an IP and no
  network is a candidate finding even if today's only caller
  happens to be unambiguous.
- **Panics reachable from the network.** Every hit from the
  mechanical sweep under `src/` is guilty until shown otherwise.
  The question is not "can this be None" but "can a client make
  this None". A panic here takes down every network at once.
- **Arithmetic on lengths and offsets.** Option encoding, DNS
  name compression and TFTP block numbering all do arithmetic on
  values a client supplied. Look for subtraction that could
  underflow, casts that could truncate, and totals that could
  exceed a buffer the code then trusts. Rust turns these into
  panics in debug and wrapping in release, so neither is safe.
- **Lease and reservation lifecycle.** Does the change preserve
  the invariant that an address is committed to at most one
  client at a time, across restart? An address handed out from a
  pool before it is durably recorded is handed out twice after a
  crash. Say where the durability point is.
- **Provenance.** Any wire-visible behaviour the diff adds or
  changes must be traceable in `docs/provenance.md` to an RFC
  section or a named observed-behaviour test. A behaviour
  justified in a comment as "what dnsmasq does", with no RFC and
  no test, is both a licence concern and an untested assumption.
- **No config file.** The daemon is configured through its API.
  Flag anything that reads configuration from a file at runtime.
  Reading a *state* file the daemon itself wrote is different and
  fine; say which one it is.
- **Duplicated logic across front-ends.** DHCP, DNS and TFTP
  resemble each other by design -- each turns a request into a
  binding-store lookup and back. Flag duplication only where a
  helper already exists and was not used, or where a front-end
  reimplements the lookup rather than calling it.

<!-- shared-block: comment-proportion v2 -->
Comment proportion (shared block; do not edit -- the canonical
copy lives in shakenfist/development at
`templates/shared-blocks/comment-proportion.md`):

- A comment or docstring earns its length by saying what the code
  cannot: the contract, the units, the failure modes, the reason a
  surprising choice is correct. Restating the code in prose is not
  documentation.
- A comment describes the code as it is now. What a block replaced,
  what was removed and which fix came when belong in the commit
  message, not the comment.
- The one exception is a previous mistake that must not be made
  again and that the implementation does not make obvious. It is
  written as the lesson ("do not X: Y happens"), not as the story
  of learning it.
- Measurements, figures, comparisons of alternatives and prose
  about user-visible behaviour go stale in a comment: they belong
  in `docs/`, the comment keeping the conclusion and a pointer.
- When the code a comment describes changes, rewrite the comment to
  fit. A paragraph appended to an existing comment is a finding.
- Treat as candidates any added comment or docstring that is longer
  than the code it documents, and any comment block over roughly
  fifteen lines attached to a body under ten. These are candidates,
  not verdicts -- a subtle algorithm, a public API contract, or a
  hard-won bug explanation can justify the length. In configuration
  (a workflow, an action, an Ansible task) the commented code is
  often one line, so the test is whether each sentence is still a
  constraint on that line.
- Where the length is not justified the finding is advisory, and
  the fix is to cut the restatement rather than delete the comment:
  keep the why, drop the line-by-line narration of the what.
- Where a repository's `source-size-ratchet` baselines comment
  blocks, it ratchets their length alone, so a block the length
  rule accepts can still fail the hook. That asks for a baseline
  entry with a reason in the pull request, not a shorter comment.
<!-- shared-block-end -->

<!-- shared-block: source-file-size v3 -->
Source file size (shared block; do not edit -- the canonical
copy lives in shakenfist/development at
`templates/shared-blocks/source-file-size.md`):

- Where a repository tracks whole-file human review, a file's cost
  is its length times how often it is touched: every change
  discards the review of the whole file, and the next session
  re-reads all of it. That, rather than taste, is why length is
  worth raising in review at all.
- Treat a source file over roughly 800 lines as a candidate to
  split, and one over roughly 1,500 as wanting a stated reason to
  stay whole. These hold whether or not a repository tracks review
  per file: tracking is what makes the cost repeat and become
  measurable, not what makes a long file expensive to read.
- There is no cap, and no file is ever forced to split: a file
  already over 1,500 lines may stay exactly that long. What it may
  not do is grow more than 5% past its baseline entry, and no file
  may cross 1,500, without a reviewed edit to the repository's
  baseline of oversize files -- the ratchet in
  shakenfist/development's `templates/source-size-ratchet/`
  checks that on every commit.
  Raising an entry is allowed: it is the stated reason, asked for
  where a reviewer cannot scroll past it. Where a repository has
  not adopted the ratchet, the push auditor applies the same rule
  by hand.
- The push auditor reads the files the diff touches, not only the
  diff. A branch that grows a file already over 800 lines is a
  finding to raise even when its own addition is small, because
  per-diff review is how slow growth gets past: every step looks
  reasonable on its own. Under 1,500 the finding opens a question
  rather than recording a defect. A raised baseline entry is
  reviewed as the decision it is, and its reason belongs in the
  pull request description.
- Generated files, vendored trees and protocol or data tables are
  exempt: they are not read the way source is, and a tool that
  counts them -- the ratchet included -- is measuring the wrong
  thing, so they belong in its exclusion list, not its baseline.
- Split along a seam that already exists -- one module's public
  entry point, one check, one subcommand, one endpoint -- so that
  a later change touches one of the pieces rather than all of
  them. A file split at a line number rather than at a seam is
  worse than the long file it replaced.
- Length is never reduced by deleting the comments and docstrings
  that explain why the code is the way it is. Those are what make
  a long file reviewable, and trading them for a line count makes
  the review worse while making the number better. A diff that
  shrinks a baselined file by deleting rationale comments or
  docstrings is a finding, not a win: the ratchet counts lines and
  cannot tell the difference, so the reviewer has to. Cut
  duplicated scaffolding first; see `comment-proportion` for what
  earns its length.
<!-- shared-block-end -->

<!-- shared-block: log-context v1 -->
Log context (shared block; do not edit -- the canonical copy
lives in shakenfist/development at
`templates/shared-blocks/log-context.md`):

- A warning or error about a request, connection or object says
  which one it was, and who asked, using what is in scope at that
  point. "Token is invalid, denying connection" with no client
  address is a finding: nobody can act on it.
- Attach the context once, where the request arrives, and log
  through that logger from then on, adding to it as more becomes
  known. Fields repeated at each call are the ones a new call
  forgets.
- Use the logger's structured fields rather than message text
  where it has them, and the names other components already use
  for the same thing, so that one query follows a request across
  all of them.
- Choose fields by name. Never log a whole request or object: it
  may carry a token, ticket or password.
- A message with no requester or object behind it, such as one
  about startup or configuration, needs none of this.
<!-- shared-block-end -->

<!-- shared-block: embedded-languages v1 -->
Embedded languages (shared block; do not edit -- the canonical
copy lives in shakenfist/development at
`templates/shared-blocks/embedded-languages.md`):

- A program in one language does not live inside a file of another:
  no Python in a shell heredoc or a `python3 -c` string, no shell
  script in a Python string. Linters, type checkers and reviewers
  read a file as the language its name says, so nothing checks the
  embedded program, and the container's quoting rules become traps
  inside it.
- The fix is to do the job in the container's own language, or to
  move the program to a file of its own that takes arguments. Length
  is not a defence: a short program is a short file.
- These are not findings:
  - Shell in a workflow `run:` step, a Makefile recipe or a
    Dockerfile, where the format requires it. More than about five
    lines is a candidate to move into a script, not a finding that
    needs a marker.
  - A short filter in awk, sed or jq, a regular expression or a
    database query: languages made to be written inside another.
  - Inline assembly through a language's own facility for it.
  - Text that is data where it sits: a fixture fed to the tool under
    test, or a template for a file being generated. A program the
    container writes out only in order to run it is not data.
- Anything else needs an exception at the site, in a comment reading
  `audit-ok: embedded-languages -- <reason>`. The reason says why a
  separate file cannot work, such as a script that must reach a host
  as one self-contained file. An embedded program with no marker, or
  a marker whose reason is only brevity or convenience, is a finding.
<!-- shared-block-end -->

<!-- shared-block: plan-references-in-code v2 -->
Plan references in code (shared block; do not edit -- the
canonical copy lives in shakenfist/development at
`templates/shared-blocks/plan-references-in-code.md`):

- Code, comments, docstrings, test names, fixture descriptions and
  configuration describe the software as it is now. Which plan,
  phase, step or decision produced a line is history, and the plan
  and the commit log already keep it. Do not write "added in phase
  5", "per decision 3", "pending step 5f" or "the phase-4 leaks
  pass": a reader of the code has not read the plan, and the
  number tells them nothing.
- A bare plan label is the same defect as the spelled-out citation:
  `D13`, `P7` (where a phase plan renumbers its decisions to avoid
  colliding with its master plan's), `F5` and `N1` (a survey's
  findings and its census). The citing file usually does not name its
  plan on the same line, so the pointer does not resolve even with
  every plan still in the tree. Retirement erases the referent
  silently: plan retirement rewrites `PLAN-*.md` pointers because
  they are machine-visible, but nothing machine-visible points at a
  bare `D5`.
- Where a comment cites a plan to explain why the code is the way
  it is, the explanation belongs in the comment. Write the reason
  -- the constraint, the measurement, the failure it prevents --
  and drop the citation. A pointer standing in for the reasoning
  costs every reader a detour, and rots when the plan is archived
  or renumbered.
- A plan link is acceptable only for work that is not built yet: a
  deliberate gap or refusal whose lifting is planned, where
  "deferred; see `PLAN-foo.md`" tells the reader the gap is known.
  The link comes out when the work lands. Prefer an issue link
  where one exists, and write a plan in another repository as an
  absolute URL; the `plan-source-references` audit checks that
  these links resolve.
- Plan documents and commit messages may cite phases and decisions
  freely; recording that history is their job.
- "Phase" in its ordinary sense -- a two-phase commit, a compiler's
  link phase -- is not a plan reference.
- A plan reference a diff adds to code is a finding to fix before
  pushing. References on lines the diff does not touch are backlog,
  not findings against the change.
<!-- shared-block-end -->

<!-- shared-block: python-version-discipline v1 -->
Python version and typing (shared block; do not edit -- the
canonical copy lives in shakenfist/development at
`templates/shared-blocks/python-version-discipline.md`):

- No syntax or standard library API newer than the floor in
  `requires-python`. Structural pattern matching, `X | Y` unions in
  annotations evaluated at runtime, `tomllib`, and
  `datetime.UTC` each raise on an interpreter the package still
  claims to support, and none of them fail in CI when CI runs only
  the newest version. This is the finding to look for first: it is
  a real break on a real user's machine, not a style point.
- New and modified code carries type hints, and mypy is expected to
  be clean over it. A project part way through a staged rollout is
  held to the new code, not to the whole tree.
- Prefer the walrus operator and f-strings where they make the code
  read better, subject to the floor above.
- Raising the floor in `requires-python` is a supported-platforms
  decision, not a convenience: it drops users. If it is genuinely
  right, the platforms table, `requires-python` and
  `constraints.python` in `renovate.json` all move together.
<!-- shared-block-end -->

Report findings as a bullet list. For each, state the file, line,
and whether it is blocking or advisory.

### 2b. Test review

| Setting | Value |
|---------|-------|
| Model | sonnet |
| Effort | medium |

**Brief for sub-agent:**

Review `git diff "${AUDIT_RANGE:-origin/develop...HEAD}"` for test
coverage.

The management session resolves that range placeholder to the
commits it wants audited. Report the insertion and deletion totals
you read; an empty diff means the work was not audited, so stop and
ask the management session for the range rather than reporting a
clean review.

Tests are Rust: unit tests beside the code, integration tests under
`teneral/tests/`, and the differential rig under
`teneral/tests/differential/`, which compares teneral's bytes with
a dnsmasq exchange captured in a lab. It runs no dnsmasq itself,
deliberately: the lab is the only lawful place dnsmasq runs, and
the phase that builds the DHCPv4 front end redeploys the
Linux-bridge lab playbook to capture into the corpus. All are run
by `make test`.

- **The two-network test.** Does every change to lookup or to the
  binding store have a test with two networks holding the *same*
  address, asserting each client gets its own answer? One network
  proves nothing about the property this project is built on.
  A missing two-network case is the characteristic gap here and
  should be reported as blocking, not advisory.
- **The malformed-input test.** Does every parser change have a
  case with a hostile input -- a length field longer than the
  buffer, a truncated option, a zero-length name, a compression
  pointer that loops? A parser tested only on well-formed packets
  is tested on the inputs that were never the risk.
- **Round trips.** Does new encode/decode code have a round-trip
  test, and ideally a property test over arbitrary inputs rather
  than a handful of literals?
- **Does the differential rig cover it?** Any change to bytes on
  the wire should have a differential case. If the behaviour
  deliberately diverges from dnsmasq, the rig should assert the
  divergence rather than omit the case, so that the difference is
  recorded rather than merely absent.
- **Durability.** Is there a test that restarts the store and
  asserts the lease survived? An in-memory-only test cannot
  distinguish "recorded" from "about to be recorded".
- **Does any test reach outside its fixture** -- a real
  interface, a privileged socket, the network, a path outside
  `tempfile`? Those pass on a developer's box and fail in CI, and
  the ones that need `CAP_NET_RAW` need to be marked so they can
  be skipped rather than silently failing.
- Are there assertions on exact log strings or rendered messages
  where the behaviour under test is the protocol result? Those
  break on wording changes and teach people to update tests
  without reading them.

<!-- shared-block: functional-test-coverage v1 -->
Functional test coverage (shared block; do not edit -- the
canonical copy lives in shakenfist/development at
`templates/shared-blocks/functional-test-coverage.md`):

- The standard is "do we run the code to do the real thing, and
  does it work as intended". Every subcommand exposed on the command
  line, and every endpoint exposed by an API, should have a test
  that exercises it for real rather than against a mock of itself.
- For a change that adds or alters user-visible behaviour, the
  question to answer is which functional test would have failed
  before it and passes after. If there is none, that is the finding,
  and it is a finding about this change rather than a note for
  later.
- Unit tests are held to no coverage percentage, but a branch that
  is reachable from outside the process and has no test is worth
  naming. Error paths and argument validation are where this bites:
  they are the code most often written once and never run again.
- Mocking the system under test proves nothing. Mock the boundary --
  the network, the clock, the hypervisor -- and let the code being
  tested actually run.
- Where a gap is real but out of scope for the change in hand, say
  so plainly and record it, rather than silently widening the
  change or silently leaving it unsaid.
<!-- shared-block-end -->

<!-- shared-block: test-tooling-separation v1 -->
Test and tooling separation (shared block; do not edit -- the
canonical copy lives in shakenfist/development at
`templates/shared-blocks/test-tooling-separation.md`):

- For each test the change adds or moves, ask what it guards: does
  an operator or user run it, or does only this repository? Tests of
  our own scripts, CI workflows, functional suite helpers, lint
  configuration and documentation checks are of the second kind.
- In a Python package those live in a `tools/` directory beneath the
  package's `tests/`, so that a reader can tell which tests cover
  production code. One among the product tests is a finding.
- What a test guards decides it, not what it imports. A tooling test
  may import product code, and the `test-tooling-separation` audit
  cannot see that it is misplaced, so look for that case.
- Shipped templates, example configuration and deployment roles are
  product. So is a test holding product code and its documentation
  together.
- No product test imports from the tooling tests. A helper both need
  sits above the two.
- This does not apply to a repository whose product is its tooling,
  or to tests which sit outside a Python package.
<!-- shared-block-end -->

<!-- shared-block: evidence-controls v1 -->
Evidence discipline (shared block; do not edit -- the canonical
copy lives in shakenfist/development at
`templates/shared-blocks/evidence-controls.md`). This applies both to
the change under review and to the findings you report about it:

- A negative result asserted without a positive control is a
  finding. "Not found" and "the query never ran" are
  indistinguishable from the result alone, so a change that reports
  nothing found must also show something being found through the
  same code path. For a pattern-based check, show the pattern
  matching a line you know is present; a judgment review satisfies
  this by naming the files it read.
- A claim says what was compared, not what kind of check was run.
  "Matches HEAD plus the one staged file" is the claim; "verified
  against HEAD" implies more than was done, and the gap between the
  two is where overclaiming lives.
- Where a document asserts a count drawn from a file, the
  reconciliation is an explicit step and the command that did it is
  recorded. A figure and its evidence in separate files drift
  silently, and a reader cannot repeat a check nobody wrote down.
- A checksum proves the bytes are the ones stored. It cannot prove
  the right bytes were stored, so treat integrity and correctness
  as separate questions with separate evidence.
- Coordinating with other agents or sessions follows `docs/swarm.md`
  in shakenfist/development.
<!-- shared-block-end -->

Report findings as a bullet list grouped by file.

### 2c. Documentation review

| Setting | Value |
|---------|-------|
| Model | sonnet |
| Effort | medium |

**Brief for sub-agent:**

Check that documentation matches the current code state. Read
`git diff "${AUDIT_RANGE:-origin/develop...HEAD}"`.

The management session resolves that range placeholder to the
commits it wants audited. Report the insertion and deletion totals
you read; an empty diff means the work was not audited, so stop and
ask the management session for the range rather than reporting a
clean review.

Then verify:

<!-- shared-block: readme-discipline v2 -->
README discipline (shared block; do not edit -- the canonical
copy lives in shakenfist/development at
`templates/shared-blocks/readme-discipline.md`):

- New user-visible features are documented in `docs/` (and
  `ARCHITECTURE.md` / `AGENTS.md` where appropriate), not by
  adding bullets to `README.md`.
- `README.md` is a pitch: what the project is, who it is for,
  minimal installation instructions, a small number of usage
  examples, and curated absolute links into `docs/`. It only
  changes when the pitch, the install story, or the
  documentation links change.
- README growth is itself a finding: if the diff adds README
  content that belongs in `docs/`, flag it as blocking and
  move it.
- A short section near the end that says where to arrange
  paid support, commercial development or sponsorship is part
  of the pitch, not growth. Keep it to a few lines and link to
  the page that holds the details, rather than copying them.
<!-- shared-block-end -->

<!-- shared-block: llm-doc-discipline v1 -->
AGENTS.md and ARCHITECTURE.md discipline (shared block; do not
edit -- the canonical copy lives in shakenfist/development at
`templates/shared-blocks/llm-doc-discipline.md`):

- `AGENTS.md` is a working guide: the conventions, invariants and
  gotchas an agent cannot infer by reading the code, plus curated
  links into `docs/`. It is loaded into every session, so every
  line costs context on every task.
- `ARCHITECTURE.md` is a map: the component inventory, how data
  moves between components, and why the shape is the way it is.
  A deep dive on one subsystem belongs in `docs/`, where humans
  benefit from it too.
- One canonical home per fact. If `docs/` covers it, link to it
  instead of restating it -- and the same rule applies between
  `AGENTS.md` and `ARCHITECTURE.md`.
- Neither file is a reference manual, a runbook, or a changelog.
  CLI flags, configuration keys, wire protocols, step-by-step
  procedures and plan history go to `docs/`.
- Growth in either file is itself a finding: if the diff adds
  content that belongs in `docs/`, flag it as blocking and move
  it.
<!-- shared-block-end -->

<!-- shared-block: diagram-discipline v1 -->
Diagram discipline (shared block; do not edit -- the canonical
copy lives in shakenfist/development at
`templates/shared-blocks/diagram-discipline.md`):

- A diagram of *structure or flow* -- components and the arrows
  between them, an ordered exchange of messages, a state machine
  -- is written as a fenced `mermaid` block, not drawn in ASCII.
  GitHub renders those natively and the mkdocs sites render them
  through `pymdownx.superfences`, so the same source is a picture
  in both places.
- Not every box of characters is a diagram. These stay as plain
  code fences, because mermaid cannot express them and would lose
  what they show: directory and file trees; memory maps, address
  space layouts and register or bit-field diagrams, where column
  alignment carries the meaning; wire-format and on-disk byte
  layouts; captured terminal output; and tables. The test is
  whether the picture is nodes and edges. Something that is a
  table with lines drawn on it is a table.
- Pick the diagram type that matches the claim: `flowchart` for
  components and data flow, `sequenceDiagram` for an ordered
  exchange between parties, `stateDiagram-v2` for a state
  machine, `erDiagram` for data relationships. A sequence drawn
  as a flowchart has thrown away the ordering it existed to show.
- A new ASCII box-and-arrow diagram in the diff is a finding.
  Converting one the diff already touches is in scope; converting
  every other diagram in the file is not, because a sweep is its
  own change and its own review.
<!-- shared-block-end -->

- In this project, the structure that reaches `ARCHITECTURE.md`
  is the layering -- the binding store, the front-ends over it,
  the datapaths beneath it, and how a request flows between them.
  A new front-end or a new datapath changes that shape; a new
  DHCP option does not. The conventions that reach `AGENTS.md`
  are the invariants an agent cannot infer: that there is no
  config file, that no GPL code may be copied in, that wire
  behaviour needs a provenance row, and that lookup changes need
  a two-network test.
- `docs/provenance.md` is this repository's unusual document and
  the one most likely to rot. Every wire-visible behaviour has a
  row naming the RFC section or the observed-behaviour test it
  came from. Check that the diff's new behaviour has one, and
  that it says which of the two it is.
- A deep dive on one front-end, the API reference, a runbook, or
  the differential rig's own documentation belongs in `docs/`,
  with a summary and a link left behind in `ARCHITECTURE.md` --
  not inlined into it.
- The API is the product's interface, so a change to it is a
  documentation change by definition. An endpoint, field or event
  added without its reference page updated is a finding.

<!-- shared-block: reading-guide-discipline v1 -->
Reading guide discipline (shared block; do not edit -- the
canonical copy lives in shakenfist/development at
`templates/shared-blocks/reading-guide-discipline.md`):

- Where the project carries a reading guide,
  `docs/reading-guide.md` is an order to read its code in and
  what to look at in each file: the invariants a file keeps,
  where a mistake would be subtle, and what to read beside it.
  The top-level `README.md` links it, so somebody who was never
  told finds it anyway. The `reading-guide` consistency
  criterion decides which projects need one; this is what review
  asks of it once it is there.
- A diff that adds, moves, splits or renames a file the guide
  names leaves the guide wrong, and a guide describing code that
  is not there is worse than none. Fixing it belongs in the same
  branch; leaving it is a finding.
- The guide names code by symbol rather than by line number, and
  states the conventions that hold everywhere once, at the
  front, rather than a file at a time.
- **If the guide has to explain something that makes no sense,
  the finding is in the code and not in the guide.** A seam that
  has to be apologised for, a flow the reader is walked around
  rather than through, a file whose contents can only be
  explained by how it came to be: write the explanation down,
  and then raise the refactor it is asking for. A reading guide
  is the cheapest structural review a project gets -- nothing
  else makes somebody state, in order and in prose, what each
  part of the system is for -- and a design that cannot survive
  being stated that way has already told you something.
- That refactor is a finding, not a blocker on the branch under
  review. Say how large it looks and where it should land --
  here, or as a plan of its own -- and leave the decision with
  the operator.
<!-- shared-block-end -->

<!-- shared-block: plan-phase-references v1 -->
Plan phase references (shared block; do not edit -- the canonical
copy lives in shakenfist/development at
`templates/shared-blocks/plan-phase-references.md`):

- Documentation outside plans directories describes the current
  state of the software, not the history of how it was built. Do
  not write "implemented in phase 5" or "since phase 3 of the
  two-tier CI plan": a reader wants to know whether a feature
  exists, not which phase of which plan delivered it.
- If a documented behaviour is implemented, describe it plainly.
  If it is planned but not yet implemented, link to the master
  plan in `docs/plans/` instead of citing a phase number.
- Reserve the word "phase" for plan documents. A procedural
  document describing a live multi-stage process (a release
  runbook, say) should call its stages "steps" or "stages", so
  that a phase reference in `docs/` is always a plan smell.
- The consistency audit greps `README.md` and `docs/` (excluding
  plans directories) for "phase <number>". Append
  `<!-- audit-ok: phase-reference -->` to a line only when the
  reference is genuinely not about an implementation plan.
<!-- shared-block-end -->

- Plan files in `docs/plans/` are up to date -- the Execution
  table reflects reality, deferred items are recorded rather than
  dropped, and the row in `docs/plans/index.md` matches. In this
  repository each phase is planned in a file of its own, named
  for its master plan -- `PLAN-<plan>-phase-NN-descriptive.md`,
  so `PLAN-teneral-implementation-phase-07a-home-lan.md` today --
  so the master plan's Execution table carries a `Plan` column.
  Check that every row past `Proposed` names a file that exists,
  and names it as a markdown link. Do **not** report a missing
  file for a `Proposed` row: phase files are written one at a
  time as each phase is reached rather than up front, which the
  master plan states above its table, so a `Proposed` row names
  the file the phase will get and the push-audit row names `-`.
  Phase files carry no status of their own -- the Execution row
  is the whole record of it -- so there is no file-to-row status
  to cross-check.

Report findings as a bullet list. "No documentation gaps found"
is a valid answer.

### 2d. Security review

| Setting | Value |
|---------|-------|
| Model | opus |
| Effort | high |

**Brief for sub-agent:**

Security review of
`git diff "${AUDIT_RANGE:-origin/develop...HEAD}"`. Read the
actual code, not just the diff summary.

The management session resolves that range placeholder to the
commits it wants audited. Report the insertion and deletion totals
you read; an empty diff means the work was not audited, so stop and
ask the management session for the range rather than reporting a
clean review.

The threat model: this daemon listens on unauthenticated network
segments, serves many networks from one process, assigns the
addresses those networks run on, and will eventually serve
instance metadata that contains credentials. The attacker is any
client on any one of those segments. The interesting
vulnerabilities are ones that cross from one network to another,
or that let a client influence another client's configuration.

- **Cross-network isolation.** The central property. Can a client
  on network A obtain, influence or corrupt an answer belonging to
  network B? Look at every cache, index and shared buffer the diff
  touches, and at anything keyed by an address or a MAC rather
  than by `(network, identity)` -- both are attacker-chosen and
  neither is unique across networks. A finding here is critical
  by default.
- **Metadata confidentiality.** Where the metadata front-end
  exists, the binding that maps a request to a content blob is
  an authorisation decision. Is it made from the interface the
  request arrived on and the binding store, or from something the
  client sent? A `Host:` header, an X-Forwarded-For, or a
  client-supplied instance id used to select content is a
  credential disclosure.
- **Identity spoofing.** A DHCP client supplies its own MAC,
  client identifier and hostname. Can a client claim another's
  reservation, or cause a DNS record to be published for a name
  it does not own? Hostname registration from DHCP is the obvious
  path: a client that can register `router` or `*` for its own
  address redirects its neighbours.
- **Remote denial of service.** A panic, an unbounded allocation
  driven by a length field, an unbounded loop on a DNS
  compression pointer, or a lease pool a single client can
  exhaust. Consolidation means one client's packet can take out
  every network, so availability findings are rated a step higher
  here than they would be in a per-network daemon.
- **Privilege.** Raw sockets, `AF_PACKET`, binding port 67 and
  `setns` all need privilege. Does the diff widen what the daemon
  holds, hold it longer than the socket setup, or drop
  capabilities later than it could? Does any new `unsafe` have a
  SAFETY comment naming the invariant it relies on?
- **The API is the control plane.** Is it authenticated, and is
  it bound somewhere a tenant cannot reach? An unauthenticated
  API that can create a binding is an unauthenticated API that
  can assign an address and publish a name on any network.
- **Upstream DNS.** Where the diff touches forwarding: are
  responses matched on query id *and* question *and* source, is
  the source port random, and is a response from an unexpected
  source dropped? Cache poisoning is the classic finding in this
  code.
- **Secrets.** Does the diff add anything that looks like a
  credential, or log one? Metadata content and API tokens must
  not reach the log at any level.

<!-- shared-block: path-traversal-review v1 -->
Path construction from outside data (shared block; do not edit --
the canonical copy lives in shakenfist/development at
`templates/shared-blocks/path-traversal-review.md`):

- Treat as a candidate any filesystem path built from a value the
  process did not choose: a request parameter, an image name, tag or
  digest, a layer path, an archive member name, a filename out of a
  configuration file or a database row.
- The question is not whether the value looks dangerous but whether
  the resulting path is *proved* to stay inside its intended base
  directory. Resolve the joined path with `os.path.realpath()` and
  verify it still starts with the base; a check on the untrusted
  component alone is defeated by symlinks and by encodings the
  check did not anticipate.
- Prefer a helper that cannot be forgotten at a call site --
  `safe_path_join()` in occystrap, or the framework's own
  (`send_from_directory` in Flask) -- over an inline guard repeated
  at each join.
- Archive extraction is the case most often missed: a member name
  inside a tarball or zip is attacker-controlled in exactly the same
  way as a request parameter.
- Where a bare join is correct because every component is
  process-chosen, say so in a comment rather than leaving the
  reader to re-derive it.
<!-- shared-block-end -->

Report findings with severity (critical / high / medium / low /
informational). For each, state the file, line, the vulnerability
class, and a recommended fix.

## Management session checklist

After all agents complete:

- [ ] Wave 1 passed (`pre-commit` clean, `make lint`, `make test`
      and `make deny` clean, greps reviewed).
- [ ] Every wave 2 report stated the insertions and deletions it
      read, the totals match the audited range, and each sub-agent
      was handed the resolved range rather than its expansion. A
      report that fails any of these is re-run, not triaged.
- [ ] Wave 2 findings reviewed.
- [ ] Any blocking findings from 2a/2b/2c fixed and re-verified.
- [ ] Security findings assessed -- critical and high must be
      fixed before push. A cross-network isolation finding is
      critical by default.
- [ ] Every change to lookup or to the binding store has a test
      with two networks holding the same address.
- [ ] Every wire-visible behaviour the diff adds has a row in
      `docs/provenance.md` naming an RFC section or an
      observed-behaviour test.
- [ ] No GPL or AGPL dependency entered the tree, and
      `cargo deny check` is what proves it.
- [ ] No configuration file parser was added.
- [ ] Any phase that landed in another repository
      (`homelab-deployments-lfs`, `shakenfist`) recorded its
      `<repo> <sha> (#pr)` in the plan, and was audited against
      that repository's default branch.
- [ ] Commit history is clean -- no fixups that should be
      squashed, no accidental files, no WIP messages.
- [ ] Branch is up to date with `origin/develop`.
- [ ] Ready to push.
